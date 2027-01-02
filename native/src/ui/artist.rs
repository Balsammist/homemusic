use super::*;

pub(super) fn count_label(count: usize, forms: [&str; 3]) -> String {
    let form = if (11..=14).contains(&(count % 100)) {
        forms[2]
    } else {
        match count % 10 {
            1 => forms[0],
            2..=4 => forms[1],
            _ => forms[2],
        }
    };
    format!("{count} {form}")
}

pub(super) fn album_count_label_name(path: &str) -> Option<String> {
    (path.starts_with("/api/nd/artists/") || path.starts_with("/api/catalog/artist/"))
        .then(|| format!("artist-album-count:{path}"))
}

fn album_count_text(count: u64) -> String {
    count_label(count as usize, ["альбом", "альбома", "альбомов"])
}

fn update_album_count_labels(widget: &gtk::Widget, counts: &HashMap<String, u64>) {
    if let Some(path) = widget.widget_name().strip_prefix("artist-album-count:")
        && let Some(&count) = counts.get(path)
        && let Some(label) = widget.downcast_ref::<gtk::Label>()
    {
        label.set_text(&album_count_text(count));
        label.set_visible(true);
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        update_album_count_labels(&widget, counts);
        child = widget.next_sibling();
    }
}

impl Ui {
    pub(super) fn artist_album_subtitle(&self, path: &str) -> String {
        self.artist_album_counts.borrow().get(path).map_or_else(String::new, |&count| album_count_text(count))
    }

    pub(super) fn load_artist_album_counts(&self, generation: Generation) {
        let cached = self.artist_album_counts.borrow();
        let lookups: Vec<_> = self.source_items.borrow().iter().filter_map(|item| {
            let Item::Card { title, path, .. } = item else { return None };
            if cached.contains_key(path) {
                return None;
            }
            if let Some(reference) = path.strip_prefix("/api/catalog/artist/")
                && reference.starts_with("dz:")
            {
                Some((path.clone(), "ref", reference.to_owned()))
            } else if album_count_label_name(path).is_some() && !title.is_empty() {
                Some((path.clone(), "name", title.clone()))
            } else {
                None
            }
        }).collect();
        if lookups.is_empty() {
            return;
        }
        let api = self.api.clone();
        let latest = self.page.latest();
        let tx = self.tx.clone();
        self.enrichment.run(move || {
            for batch in lookups.chunks(6) {
                if !latest.accepts(generation) {
                    break;
                }
                let query: Vec<_> = batch.iter().map(|(_, key, value)| (*key, value.as_str())).collect();
                if let Ok(result) = api.query_with_timeout(
                    "/api/catalog/artist-album-counts", &query, Duration::from_secs(16),
                ) {
                    let counts: HashMap<_, _> = batch.iter().filter_map(|(path, _, value)| {
                        result[value.as_str()].as_u64().map(|count| (path.clone(), count))
                    }).collect();
                    if !counts.is_empty() {
                        let _ = tx.send_blocking(Event::ArtistAlbumCounts(generation, counts));
                    }
                }
            }
        });
    }

    pub(super) fn apply_artist_album_counts(&self, generation: Generation, counts: HashMap<String, u64>) {
        self.artist_album_counts.borrow_mut().extend(counts.iter().map(|(path, &count)| (path.clone(), count)));
        if self.page.generation() != generation {
            return;
        }
        let update = |item: &mut Item| {
            if let Item::Card { path, sub, .. } = item && let Some(&count) = counts.get(path) {
                *sub = album_count_text(count);
                return true;
            }
            false
        };
        for item in self.source_items.borrow_mut().iter_mut() {
            update(item);
        }
        for (index, item) in self.items.borrow_mut().iter_mut().enumerate() {
            if update(item)
                && let Some(object) = self.model.item(index as u32).and_downcast::<glib::BoxedAnyObject>()
            {
                *object.borrow_mut::<Item>() = item.clone();
            }
        }
        update_album_count_labels(self.window.upcast_ref(), &counts);
    }

    pub(super) fn fill_artist(self: &Rc<Self>, v: &Value) {
        self.artist_covers.borrow_mut().clear();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(160), move || {
            if let Some(u) = weak.upgrade() {
                u.flush_artist_covers();
            }
        });
        while let Some(child) = self.artist_body.first_child() {
            self.artist_body.remove(&child);
        }
        let artist = v["artist"].clone();
        let name = text(&artist, "name");
        let reference = text(&artist, "ref");
        let local_id = text(&artist, "id");
        let actions = gtk::FlowBox::new();
        actions.set_selection_mode(gtk::SelectionMode::None);
        actions.set_min_children_per_line(1);
        actions.set_max_children_per_line(4);
        actions.set_halign(gtk::Align::Start);
        actions.set_column_spacing(8);
        actions.set_row_spacing(8);
        let wave = button(
            "Волна по исполнителю",
            Some("media-playlist-shuffle-symbolic"),
            "primary",
        );
        let weak_u = Rc::downgrade(self);
        let seed = if reference.is_empty() {
            json!({"nd_artist_id":local_id})
        } else {
            json!({"artist_ref":reference})
        };
        wave.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.request(
                "wave".into(),
                "/api/wave/start".into(),
                vec![],
                Some(json!({"seed":seed,"client":"native/0.4","origin":"artist_page"})),
            )
        });
        actions.insert(&wave, -1);
        let info = button("Об исполнителе", Some("text-x-generic-symbolic"), "tonal");
        let weak_u = Rc::downgrade(self);
        let artist_name = name.clone();
        info.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            details::show_artist(&u.window, u.api.clone(), artist_name.clone())
        });
        actions.insert(&info, -1);
        let releases = ["albums", "singles"].into_iter()
            .flat_map(|key| v[key].as_array().into_iter().flatten())
            .filter_map(|album| {
                let path = if let Some(reference) = album["ref"].as_str() {
                    format!("/api/catalog/album/{reference}")
                } else {
                    format!("/api/nd/albums/{}", album["id"].as_str()?)
                };
                Some((text(album, "title"), path))
            }).collect::<Vec<_>>();
        if !releases.is_empty() {
            let download = button("Скачать релизы", Some("folder-download-symbolic"), "flat");
            download.set_widget_name("artist-download-releases");
            let u = Rc::downgrade(self);
            let name = name.clone();
            download.connect_clicked(move |_| {
                if let Some(u) = u.upgrade() {
                    u.select_releases(&name, releases.clone());
                }
            });
            actions.insert(&download, -1);
        }
        let like = icon_button("emblem-favorite-symbolic", "Нравится исполнитель", "flat");
        let initial = artist["starred"].as_bool().unwrap_or(false)
            || self.favorites_snapshot.borrow()["subjects"]
                .as_array()
                .is_some_and(|s| {
                    s.iter().any(|s| {
                        s["target_type"] == "artist"
                            && s["liked"] == true
                            && ((!reference.is_empty() && s["ref"] == reference)
                                || (!local_id.is_empty() && s["nd_id"] == local_id))
                    })
                });
        let liked = Rc::new(Cell::new(initial));
        set_like_icon(&like, initial);
        let weak_u = Rc::downgrade(self);
        let target = if reference.is_empty() {
            json!({"target_type":"artist","nd_artist_id":local_id,"target_data":{"name":name}})
        } else {
            json!({"target_type":"artist","ref":reference,"target_data":{"name":name}})
        };
        like.connect_clicked(move |button| {
                let Some(u) = weak_u.upgrade() else { return };let desired=!liked.get();let (tx,rx)=async_channel::bounded(1);let api=u.api.clone();let target=target.clone();u.net.run(move ||{let r=api.post("/api/star",json!({"targets":[target],"unstar":!desired,"event_id":unique(),"client":"native/0.4"}));let _=tx.send_blocking(r);});let b=button.clone();let state=liked.clone();let u=u.clone();glib::spawn_future_local(async move{match rx.recv().await{Ok(Ok(_))=>{state.set(desired);set_like_icon(&b,desired);let api=u.api.clone();let tx=u.tx.clone();u.net.run(move ||{let _=tx.send_blocking(Event::Stars(api.get("/api/starred")));});},Ok(Err(e))=>u.notice(&e,true),_=>()}});});
        actions.insert(&like, -1);
        self.artist_body.append(&actions);
        let top: Vec<_> = api::tracks(&v["top_tracks"])
            .into_iter()
            .map(|t| self.pinned(t))
            .collect();
        if !top.is_empty() {
            let popular = vbox(4);
            popular.set_widget_name("artist-popular-tracks");
            let title = label("Популярные треки", "section-title");
            title.set_margin_bottom(8);
            popular.append(&title);
            let tracks = Rc::new(top.clone());
            for (index, track) in top.iter().take(5).enumerate() {
                let u = Rc::downgrade(self);
                let tracks = tracks.clone();
                let row = self.track_action_row(index, track, move || {
                    let Some(u) = u.upgrade() else { return };
                    if u.current.borrow().as_ref().is_some_and(|current| {
                        current.reference == tracks[index].reference
                    }) {
                        u.toggle_play();
                        return;
                    }
                    u.invalidate_continuation();
                    u.leave_wave();
                    u.set_queue_source(&u.title.text());
                    u.queue_context.set("artist");
                    u.user_queue_end.set(0);
                    *u.queue_original.borrow_mut() = tracks.as_ref().clone();
                    *u.queue.borrow_mut() = tracks.as_ref().clone();
                    u.play_index(index);
                });
                row.set_widget_name(&format!("artist-popular-{index}"));
                popular.append(&row);
            }
            self.artist_body.append(&popular);
        }
        if top.len() > 5 {
            let more = button("Показать все", None, "tonal");
            more.set_widget_name("artist-all-tracks");
            let weak = Rc::downgrade(self);
            let path = if reference.is_empty() {
                format!("/api/nd/artists/{local_id}")
            } else {
                format!("/api/catalog/artist/{reference}")
            };
            let route = format!("artist_tracks:{path}");
            let snapshot = json!({"artist": artist, "top_tracks": top});
            more.connect_clicked(move |source| {
                let Some(u) = weak.upgrade() else { return };
                u.remember_page(&route, &snapshot);
                u.navigate_from_widget(&route, source);
            });
            self.artist_body.append(&more);
        }
        for (field, title) in [
            ("albums", "Альбомы"),
            ("singles", "Синглы и EP"),
            ("compilations", "Сборники"),
        ] {
            let releases = v[field].as_array().cloned().unwrap_or_default();
            if releases.is_empty() {
                continue;
            }
            self.artist_body.append(&label(
                title,
                "section-title",
            ));
            let flow = gtk::FlowBox::new();
            flow.set_selection_mode(gtk::SelectionMode::None);
            flow.set_min_children_per_line(2);
            flow.set_max_children_per_line(12);
            flow.set_column_spacing(8);
            flow.set_row_spacing(16);
            flow.set_halign(gtk::Align::Start);
            flow.set_widget_name("artist-discography");
            self.append_releases(&flow, &releases, 0, 12);
            self.artist_body.append(&flow);
            if releases.len() > 12 {
                let more = button("Показать ещё", None, "tonal");
                let weak_u = Rc::downgrade(self);
                let flow = flow.clone();
                let offset = Rc::new(Cell::new(12));
                more.connect_clicked(move |b| {
                    let Some(u) = weak_u.upgrade() else { return };
                    let start = offset.get();
                    u.append_releases(&flow, &releases, start, 12);
                    offset.set(start + 12);
                    b.set_visible(offset.get() < releases.len());
                });
                self.artist_body.append(&more);
            }
        }
    }
    fn append_releases(
        self: &Rc<Self>,
        flow: &gtk::FlowBox,
        releases: &[Value],
        offset: usize,
        count: usize,
    ) {
        for album in releases.iter().skip(offset).take(count) {
            let path = if let Some(reference) = album["ref"].as_str() {
                format!("/api/catalog/album/{reference}")
            } else {
                format!("/api/nd/albums/{}", text(album, "id"))
            };
            let subtitle = [year_text(album), text(album, "artist")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            let cover = album["cover_url"].as_str().map(str::to_owned)
                .or_else(|| album["cover_art"].as_str().map(|id| format!("/api/nd/cover/{id}?size=96")))
                .unwrap_or_default();
            flow.insert(
                &self.build_media_card(
                    &text(album, "title"),
                    &subtitle,
                    &path,
                    &cover,
                    false,
                ),
                -1,
            );
        }
    }
    pub(super) fn open_album(self: &Rc<Self>, track: &Track) {
        self.open_album_from(track, false);
    }

    pub(super) fn open_album_from(self: &Rc<Self>, track: &Track, from_now: bool) {
        let route = if let Some(id) = track.nd_album_id.as_deref().filter(|s| !s.is_empty()) {
            Some(format!("/api/nd/albums/{id}"))
        } else {
            track.album_ref.as_deref().filter(|s| !s.is_empty()).map(|reference| {
                if let Some(id) = reference.strip_prefix("nd:") {
                    format!("/api/nd/albums/{id}")
                } else {
                    format!("/api/catalog/album/{reference}")
                }
            })
        };
        if let Some(route) = route {
            let canonical_art = from_now && (route.starts_with("/api/nd/albums/") || {
                let art = self.current.borrow().as_ref().map(Track::cover).unwrap_or_default();
                !art.is_empty() && self.cache.borrow().iter().any(|(key, album)| {
                    key == &route && album["cover_url"].as_str().is_some_and(|cover| {
                        cover.split('?').next() == art.split('?').next()
                    })
                })
            });
            self.navigate(&route, false);
            if canonical_art && let Some(paintable) = self.now_picture.paintable() {
                if self.page.loading() {
                    if let Some(title) = track.album_title.as_deref().filter(|title| !title.trim().is_empty()) {
                        self.title.set_text(title);
                    }
                    self.page_cover.set_paintable(Some(&paintable));
                    self.page_cover.set_visible(true);
                }
                self.artwork_layer.fly(&self.now_picture, &self.page_cover, self.motion_mode.get());
            }
        } else if !track.reference.is_empty() {
            self.notice("Ищем альбом этой записи…", false);
            let api = self.api.clone();
            let tx = self.tx.clone();
            let reference = track.reference.clone();
            let generation = self.page.resolve_destination();
            self.defer_navigation_source(generation);
            self.net.run(move || {
                let result = api.get(&format!("/api/catalog/track/{reference}"));
                let _ = tx.send_blocking(Event::AlbumMetadata(generation, from_now.then_some(reference), result));
            });
        } else {
            self.notice("Альбом этого трека пока неизвестен", false);
        }
    }

    pub(super) fn open_artist(self: &Rc<Self>, t: &Track) {
        if let Some(reference) = t.artist_ref.as_deref().filter(|s| !s.is_empty()) {
            let route = if let Some(id) = reference.strip_prefix("nd:") {
                format!("/api/nd/artists/{id}")
            } else {
                format!("/api/catalog/artist/{reference}")
            };
            self.navigate(&route, false);
        } else if let Some(id) = t.nd_artist_id.as_deref().filter(|s| !s.is_empty()) {
            self.navigate(&format!("/api/nd/artists/{id}"), false);
        } else {
            let generation = self.page.resolve_destination();
            self.defer_navigation_source(generation);
            let api = self.api.clone();
            let tx = self.tx.clone();
            let track = t.clone();
            self.notice("Получаем карточку исполнителя…", false);
            self.net.run(move || {
                let found = if !track.reference.is_empty() {
                    api.get(&format!("/api/catalog/track/{}", track.reference))
                        .ok()
                } else {
                    None
                };
                let mut reference = found
                    .as_ref()
                    .and_then(|v| v["artist_ref"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                if reference.is_none()
                    && (track.nd_song_id.is_some() || track.reference.starts_with("nd:"))
                {
                    if let Ok(artists) = api.get("/api/nd/artists") {
                        let matches: Vec<_> = artists
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|a| {
                                text(a, "name").trim().to_lowercase()
                                    == track.artist.trim().to_lowercase()
                            })
                            .collect();
                        if matches.len() == 1 {
                            reference = matches[0]["id"].as_str().map(|id| format!("nd:{id}"));
                        }
                    }
                }
                let result = reference
                    .map(|r| {
                        if let Some(id) = r.strip_prefix("nd:") {
                            format!("/api/nd/artists/{id}")
                        } else {
                            format!("/api/catalog/artist/{r}")
                        }
                    })
                    .ok_or_else(|| {
                        "Точная карточка исполнителя пока недоступна. Повторите нажатие позже."
                            .into()
                    });
                let _ = tx.send_blocking(Event::ArtistMetadata(generation, result));
            });
        }
    }
}
fn unique_artist<'a>(artists: &'a Value, name: &str) -> Option<&'a str> {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut matches = artists.as_array()?.iter()
        .filter(|a| text(a, "name").trim().to_lowercase() == name);
    let reference = matches.next()?["ref"].as_str()?;
    (!reference.is_empty() && matches.next().is_none()).then_some(reference)
}

pub(super) fn complete_artist(api: &Api, local: Value) -> Value {
    let name = text(&local["artist"], "name");
    if let Ok(search) = api.query_with_timeout("/api/search", &[("q", name.as_str())], Duration::from_secs(5))
        && let Some(reference) = unique_artist(&search["artists"], &name)
        && let Ok(full) = api.get_with_timeout(&format!("/api/catalog/artist/{reference}"), Duration::from_secs(4))
        && full["artist"]["ref"] == reference
        && full["top_tracks"].as_array().map_or(0, Vec::len)
            >= local["top_tracks"].as_array().map_or(0, Vec::len).min(5)
    {
        return full;
    }
    local
}

impl Ui {
    pub(super) fn flush_artist_covers(self: &Rc<Self>) {
        let height = self.artist_view.height() as f32;
        let mut pending = self.artist_covers.borrow_mut();
        let mut ready = vec![];
        pending.retain(|(weak, url)| {
            let Some(p) = weak.upgrade() else {
                return false;
            };
            let visible = p
                .compute_bounds(&self.artist_view)
                .is_some_and(|b| b.y() < height + 200. && b.y() + b.height() > -200.);
            if visible {
                ready.push((p, url.clone()));
                false
            } else {
                true
            }
        });
        drop(pending);
        for (picture, url) in ready {
            self.load_cover(&url, &picture);
        }
    }
}

/// Preserve version suffixes and known years; a shared song is not album identity.
pub(super) fn same_release(local: &Value, candidate: &Value) -> bool {
    let normalize = |value: &Value, key: &str| {
        text(value, key)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let title = normalize(local, "title");
    let artist = normalize(local, "artist");
    let year = |value: &Value| -> Option<String> {
        if let Some(y) = value["year"].as_u64() {
            return Some(y.to_string());
        }
        value["release_date"]
            .as_str()
            .or(value["year"].as_str())
            .and_then(|s| s.get(..4))
            .filter(|s| s.chars().all(|c| c.is_ascii_digit()))
            .map(String::from)
    };
    !title.is_empty()
        && !artist.is_empty()
        && title == normalize(candidate, "title")
        && artist == normalize(candidate, "artist")
        && match (year(local), year(candidate)) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

impl Ui {
    pub(super) fn display_artist(self: &Rc<Self>, v: &Value) {
        search::set_link_enabled(&self.title, true);
        self.fill_artist(v);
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
    }
    pub(super) fn receive_artist_metadata(
        self: &Rc<Self>,
        generation: Generation,
        result: Result<String, String>,
    ) {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn artist_lookup_does_not_pick_the_first_namesake() {
        let a = json!({"name":"Example", "ref":"dz:1"});
        let b = json!({"name":"EXAMPLE", "ref":"dz:2"});
        assert_eq!(unique_artist(&json!([a]), " example "), Some("dz:1"));
        assert_eq!(unique_artist(&json!([a, b]), "Example"), None);
        assert_eq!(unique_artist(&json!([a]), "Something else"), None);
    }

    #[test]
    fn album_match_rejects_empty_identity_other_artist_and_versions() {
        let local = json!({"title":"Реанимация", "artist":"Гражданская Оборона", "year":2017});
        assert!(same_release(
            &local,
            &json!({"title":"реанимация", "artist":"гражданская  оборона", "release_date":"2017-01-01"})
        ));
        assert!(!same_release(
            &local,
            &json!({"title":"Реанимация", "artist":"Другой исполнитель"})
        ));
        assert!(!same_release(
            &local,
            &json!({"title":"Реанимация (Live)", "artist":"Гражданская Оборона"})
        ));
        assert!(!same_release(
            &local,
            &json!({"title":"Реанимация", "artist":"Гражданская Оборона", "year":2004})
        ));
        assert!(!same_release(&json!({}), &json!({})));
    }
}

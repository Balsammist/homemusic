use super::*;

impl Ui {
    pub(super) fn defer_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
        self.cover_bindings.borrow_mut().insert(
            picture.as_ptr() as usize,
            (picture.downgrade(), format!("deferred|{source}")),
        );
        self.deferred_covers.borrow_mut().insert(
            picture.as_ptr() as usize,
            (picture.downgrade(), source.into()),
        );
    }
    pub(super) fn flush_deferred_covers(self: &Rc<Self>) {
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
    pub(super) fn set_loaded_cover(&self, picture: &gtk::Picture, texture: &gdk::Texture) {
        if picture.paintable().as_ref() == Some(texture.upcast_ref::<gdk::Paintable>()) {
            return;
        }
        picture.set_paintable(Some(texture));
        picture.set_visible(true);
        if picture == &self.mini_picture && read_pref("palette_source").as_str() == Some("cover") {
            theme::update_cover(&self.theme.provider, picture);
            self.timeline.canvas.queue_draw();
        }
        if picture == &self.now_picture {
            self.now_symbol.set_opacity(0.);
        }
        if picture == &self.now_picture || picture == &self.mini_picture {
            motion::page(picture, self.motion_mode.get());
        }
    }

    pub(super) fn bind_queue_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
        let id = picture.as_ptr() as usize;
        self.deferred_covers.borrow_mut().remove(&id);
        if !source.is_empty() {
            let key = format!("{}|{source}", Self::cover_size(picture));
            if let Some((_, texture)) = self.cover_cache.borrow().iter().find(|(k, _)| k == &key) {
                self.cover_bindings
                    .borrow_mut()
                    .insert(id, (picture.downgrade(), key));
                self.set_loaded_cover(picture, texture);
                return;
            }
            if picture.paintable().is_some()
                && self
                    .cover_bindings
                    .borrow()
                    .get(&id)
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

    pub(super) fn player_cover_size(&self) -> i32 {
        // Bucket by panel width so dragging the divider cannot fill the texture cache.
        let width = self.right_width.get();
        let edge = match width {
            ..=288 => 288,
            ..=384 => 384,
            _ => 480,
        };
        (edge * self.now_picture.scale_factor()).min(960)
    }

    pub(super) fn refresh_player_cover(self: &Rc<Self>) {
        if let Some(track) = self.current.borrow().as_ref() {
            let size = self.player_cover_size();
            let bound = self
                .cover_bindings
                .borrow()
                .get(&(self.now_picture.as_ptr() as usize))
                .is_some_and(|(_, key)| key.starts_with(&format!("{size}|")));
            if !bound {
                self.load_cover(&track.player_cover(), &self.now_picture);
            }
        }
    }

    pub(super) fn cover_size(picture: &gtk::Picture) -> i32 {
        match (picture.width_request(), picture.scale_factor() > 1) {
            (161.., _) | (65..=160, true) => 384,
            (65..=160, false) => 192,
            (..=64, true) => 128,
            _ => 96,
        }
    }

    pub(super) fn load_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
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

    pub(super) fn receive_cover(
        self: &Rc<Self>,
        url: String,
        result: Result<gdk::Texture, String>,
    ) {
        self.cover_pending.borrow_mut().remove(&url);
        let waiters = self.cover_waiters.borrow_mut().remove(&url);
        if result.is_err() {
            // Fall back only for the track still bound to this request.
            let current_art = self
                .cover_bindings
                .borrow()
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
                        && self
                            .cover_bindings
                            .borrow()
                            .get(&(p.as_ptr() as usize))
                            .is_some_and(|(_, key)| key == &url)
                    {
                        self.set_loaded_cover(&p, &texture);
                    }
                }
            }
            let mut cache = self.cover_cache.borrow_mut();
            cache.push_back((url, texture));
            while cache.len() > 80
                || cache
                    .iter()
                    .map(|(_, image)| image.width() as usize * image.height() as usize * 4)
                    .sum::<usize>()
                    > 18 * 1024 * 1024
            {
                cache.pop_front();
            }
        }
    }
}

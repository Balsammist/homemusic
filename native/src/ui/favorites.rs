use super::*;

impl Ui {
    pub(super) fn favorite(self: &Rc<Self>, track: &Track, liked: bool) {
        if !self
            .favorite_pending
            .borrow_mut()
            .insert(track.reference.clone())
        {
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

    pub(super) fn receive_stars(self: &Rc<Self>, result: Result<Value, String>) {
        if let Ok(v) = result {
            self.stars_loaded.set(true);
            self.retain_liked_artists(&v);
            *self.favorites_snapshot.borrow_mut() = v.clone();
            *self.stars.borrow_mut() = pins::favorite_refs(&v);
        }
    }
    pub(super) fn receive_favorite(
        self: &Rc<Self>,
        reference: String,
        liked: bool,
        result: Result<Value, String>,
    ) {
        self.favorite_pending.borrow_mut().remove(&reference);
        match result {
            Err(e) => self.notice(&e, true),
            Ok(_) => {
                if liked
                    && let Some(track) = self
                        .current
                        .borrow()
                        .as_ref()
                        .filter(|track| track.reference == reference)
                {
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
                    self.collection_writer
                        .run(move || collection_disk::forget(&path));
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
}

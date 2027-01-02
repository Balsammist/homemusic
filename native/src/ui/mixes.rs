use super::*;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Ui {
    pub(super) fn personal_mixes(&self) -> std::cell::Ref<'_, Value> {
        std::cell::Ref::map(self.mixes.borrow(), |m| &m.snapshot)
    }

    pub(super) fn bind_mix_controls(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.personal_refresh.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.refresh_personal_mixes();
            }
        });
        let weak = Rc::downgrade(self);
        self.personal_rename.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.rename_personal_mix();
            }
        });
    }

    pub(super) fn reload_mixes(&self) {
        self.mixes.borrow_mut().invalidate();
        self.poll_mixes();
    }

    pub(super) fn poll_mixes(&self) {
        self.mixes.borrow_mut().poll(now(), || {
            let api = self.api.clone();
            let tx = self.tx.clone();
            self.net.run(move || {
                let _ = tx.send_blocking(Event::PersonalMixes(api.get("/api/mixes/personal")));
            })
        });
    }

    pub(super) fn receive_mixes(self: &Rc<Self>, result: Result<Value, String>) {
        let page = self.page.route().clone();
        let update = self.mixes.borrow_mut().receive(now(), &page, result);
        let Some(update) = update else {
            self.poll_mixes();
            return;
        };
        self.personal_refresh.set_sensitive(!update.building);
        self.personal_refresh.set_label(if update.building {
            "Собирается…"
        } else {
            "Обновить микс"
        });
        if update.sidebar {
            self.fill_personal_sidebar();
            self.refresh_playlist_index();
        }
        if update.home {
            self.fill_home();
        }
        if update.reopen {
            self.navigate(&page, false);
        }
    }

    pub(super) fn refresh_personal_mixes(self: &Rc<Self>) {
        let page = self.page.route();
        let Some(id) = page.strip_prefix("personal:") else {
            return;
        };
        let Some(id) = crate::personal_mixes::group(&self.personal_mixes(), id)
            .and_then(|g| g["id"].as_str())
            .map(str::to_owned)
        else {
            return;
        };
        self.request_mix_refresh(Some(&id));
    }

    pub(super) fn request_mix_refresh(&self, series: Option<&str>) {
        let endpoint = match series {
            Some(id) => format!("/api/mixes/personal/{id}/refresh"),
            None => "/api/mixes/personal/refresh".to_owned(),
        };
        let all = series.is_none();

        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.net.run(move || {
            let result = api.post(&endpoint, json!({}));
            let message = if result.as_ref().is_ok_and(|value| value["queued"] == true) {
                if all {
                    "Собираем все миксы"
                } else {
                    "Собираем выбранный микс"
                }
            } else if all {
                "Миксы уже собираются или обновлялись за последние 15 минут"
            } else {
                "Микс уже собирается или недавно обновился"
            };
            let _ = tx.send_blocking(Event::Notice(result, message.into()));
            let _ = tx.send_blocking(Event::PersonalRefreshed);
        }) {
            self.notice("Сеть занята. Попробуйте ещё раз.", false);
        } else {
            self.mixes.borrow_mut().refresh_started();
            self.personal_refresh.set_sensitive(false);
        }
    }

    pub(super) fn rename_personal_mix(self: &Rc<Self>) {
        let page = self.page.route().clone();
        let Some(id) = page
            .strip_prefix("personal:")
            .filter(|id| *id != "supermix")
        else {
            return;
        };
        let Some(title) = self.personal_mixes()["groups"]
            .as_array()
            .and_then(|groups| groups.iter().find(|group| group["id"].as_str() == Some(id)))
            .and_then(|group| group["title"].as_str())
            .map(str::to_owned)
        else {
            return;
        };
        let dialog = viewer::Reader::new(&self.window, "Название микса", (400, 180));
        let content = vbox(12);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        let entry = gtk::Entry::builder().text(title).max_length(256).build();
        entry.set_widget_name("personal-mix-name");
        content.append(&entry);
        let actions = hbox(8);
        for (caption, reset) in [("Сохранить", false), ("Сбросить имя", true)] {
            let button = button(caption, None, if reset { "tonal" } else { "primary" });
            let (owner, dialog, entry, path) = (
                Rc::downgrade(self),
                dialog.clone(),
                entry.clone(),
                format!("/api/mixes/personal/{id}"),
            );
            button.connect_clicked(move |_| {
                let Some(ui) = owner.upgrade() else { return };
                let title = entry.text().trim().to_owned();
                if !reset && title.is_empty() {
                    return;
                }
                let (api, tx, path) = (ui.api.clone(), ui.tx.clone(), path.clone());
                if ui.net.run(move || {
                    let result =
                        api.mutate("PATCH", &path, json!({"title":(!reset).then_some(title)}));
                    let ok = result.is_ok();
                    let _ = tx.send_blocking(Event::Notice(result, "Название обновлено".into()));
                    if ok {
                        let _ = tx.send_blocking(Event::PersonalRenamed);
                    }
                }) {
                    dialog.close();
                }
            });
            actions.append(&button);
        }
        content.append(&actions);
        dialog.panel(&content, Some(entry.upcast_ref()));
    }
}

impl Ui {
    pub(super) fn load_home_mix(&self) {
        let revision = self.taste.mix_revision.get() + 1;
        self.taste.mix_revision.set(revision);
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.enrichment.run(move || {
            if let Ok(mix) = api.get_with_timeout("/api/mixes/today", Duration::from_secs(12)) {
                let _ = tx.send_blocking(Event::HomeMix(revision, mix));
            }
        });
    }

    pub(super) fn receive_home_mix(self: &Rc<Self>, revision: u64, mix: Value) {
        if revision != self.taste.mix_revision.get() {
            return;
        }
        let needed =
            self.taste.wave_needs_artists.get() || mix["onboarding"].as_bool() == Some(true);
        self.show_taste(needed);
        if needed && self.page.route().as_str() == "home" && self.status.text() == api::NOT_FOUND {
            self.notice("", false);
        }
        let tracks: Vec<_> = api::tracks(&mix["mix"]["tracks"])
            .into_iter()
            .take(4)
            .collect();
        let daily = tracks
            .first()
            .map(|track| (text(&mix["mix"], "nd_playlist_id"), track.cover()));
        if *self.daily_playlist.borrow() != daily {
            self.daily_playlist.replace(daily);
            self.refresh_playlist_index();
        }
        for (p, t) in self.mix_pictures.iter().zip(tracks.iter()) {
            self.load_cover(&t.cover(), p);
        }
    }
    pub(super) fn receive_personal_refreshed(self: &Rc<Self>) {
        self.mixes.borrow_mut().refresh_finished();
        self.poll_mixes();
    }
}

use super::*;

const PANEL_FIRST_ROWS: usize = 18;
pub(super) const QUEUE_FIRST_ROWS: usize = 16;
const QUEUE_BATCH: usize = 6;
const HISTORY_BATCH: usize = 12;

#[derive(Clone, PartialEq)]
enum QueueRow {
    Track(usize, Track),
    LoadMore,
}

#[derive(PartialEq)]
pub(super) struct QueuePresentation {
    grouped: bool,
    current: usize,
    has_current: bool,
    manual_end: usize,
    source: Option<String>,
}

pub(super) const PANEL_TABS: [&str; 3] = ["now", "queue", "history"];

fn queue_track(item: &glib::WeakRef<gtk::ListItem>) -> Option<Track> {
    let object = item.upgrade()?.item().and_downcast::<glib::BoxedAnyObject>()?;
    match &*object.borrow::<QueueRow>() {
        QueueRow::Track(_, track) => Some(track.clone()),
        QueueRow::LoadMore => None,
    }
}

fn history_track(item: &glib::WeakRef<gtk::ListItem>) -> Option<Track> {
    let object = item.upgrade()?.item().and_downcast::<glib::BoxedAnyObject>()?;
    let track = object.borrow::<Track>().clone();
    Some(track)
}

#[derive(Default)]
pub(super) struct Prefetch {
    refs: Vec<String>,
    busy: bool,
    retry: Option<Instant>,
}

impl Ui {
    // Re-evaluate on the playback tick so edits, wave refills and source pins all
    // follow the same path. Serialize requests: the Hub replaces its previous list.
    pub(super) fn prefetch_queue(&self) {
        let queue = self.queue.borrow();
        let wrap = self.repeat.get() == 1 && self.wave.borrow().is_none();
        let refs: Vec<_> = queue.iter().skip(self.index.get() + 1)
            .chain(queue.iter().take(if wrap { self.index.get() } else { 0 }))
            .take(if self.repeat.get() == 2 { 0 } else { 2 })
            .map(|track| self.playback_source(track).0)
            .filter(|source| !source.starts_with("local-file:"))
            .collect();
        let mut state = self.queue_prefetch.lock().unwrap();
        if state.busy || (state.refs == refs && state.retry.is_none_or(|retry| Instant::now() < retry)) {
            return;
        }
        let api = self.api.clone();
        let pending = self.queue_prefetch.clone();
        state.busy = self.net.run(move || {
            let result = api.post_with_status("/api/listen/prefetch", json!({"refs": refs}), Duration::from_secs(5));
            let mut state = pending.lock().unwrap();
            state.busy = false;
            state.refs = refs;
            state.retry = result.err().map(|_| Instant::now() + Duration::from_secs(5));
        });
    }

    pub(super) fn set_queue_source(&self, name: &str) {
        self.clear_queue_collection();
        self.queue_context.set("queue");
        self.reset_queue_display();
        *self.queue_source.borrow_mut() = (!name.is_empty()).then(|| format!("Далее из «{name}»"));
    }

    pub(super) fn reset_queue_display(&self) {
        self.queue_extra_rows.set(0);
        if let Some(scroll) = self.queue_panel.first_child().and_downcast::<gtk::ScrolledWindow>() {
            scroll.vadjustment().set_value(0.);
        }
    }

    fn queue_display_end(&self) -> usize {
        let visible = settings::queue_display_limit().saturating_add(self.queue_extra_rows.get());
        self.index.get().saturating_add(visible).min(self.queue.borrow().len())
    }

    pub(super) fn leave_wave(&self) {
        self.wave_tuning.cancel_launch();
        if self.personal_wave_active() {
            let mut saved = self.playback_snapshot();
            let queue = self.queue.borrow();
            saved["covers"] = json!([self.current.borrow().as_ref(), queue.get(self.index.get() + 1)]
                .map(|t| t.map(|track| home_art::preview_urls(std::slice::from_ref(track)))));
            self.suspended_wave.replace(saved);
        }
        self.wave.take();
        self.set_wave_buffer(&Value::Null);
        self.consecutive_wave_failures.set(0);
    }

    fn playback_snapshot(&self) -> Value {
        json!({"version":1,"queue":*self.queue.borrow(),
            "original":*self.queue_original.borrow(),"index":self.index.get(),"user_queue_end":self.user_queue_end.get(),
            "queue_context":self.queue_context.get(),"wave":*self.wave.borrow(),"source":*self.queue_source.borrow(),"collection":*self.queue_collection.borrow(),
            "position":self.position_to_restore(),
            "wave_buffer_revision":self.wave_buffer_revision.get(),"wave_buffer_request":*self.wave_buffer_request.borrow(),
            "wave_strict_policy":*self.wave_strict_policy.borrow(),"wave_mood":*self.wave_mood.borrow(),
            "repeat":self.repeat.get(),"shuffled":self.shuffled.get()})
    }

    pub(super) fn save_playback(&self) {
        // Before first login the empty queue is a placeholder, not a user edit.
        if !self.settings.has_logged_in() && self.queue.borrow().is_empty() {
            return;
        }
        let mut snapshot = self.playback_snapshot();
        snapshot["suspended_wave"] = self.suspended_wave.borrow().clone();
        self.save_preferences(&[("playback", snapshot)], &[]);
    }
    pub(super) fn restore_playback(self: &Rc<Self>) {
        let mut saved = read_pref("playback");
        if saved["version"] != 1 { return; }
        self.suspended_wave.replace(saved["suspended_wave"].take());
        self.restore_queue(saved, true);
    }

    pub(super) fn resume_wave(self: &Rc<Self>) -> bool {
        let saved = self.suspended_wave.take();
        if !saved["wave"].is_string() { return false; }
        self.wave_tuning.cancel_launch();
        self.consecutive_wave_failures.set(0);
        self.restore_queue(saved, false)
    }

    fn restore_queue(self: &Rc<Self>, saved: Value, startup: bool) -> bool {
        if saved["version"] != 1 {
            return false;
        }
        let Ok(queue) = serde_json::from_value::<Vec<Track>>(saved["queue"].clone()) else {
            return false;
        };
        let index = saved["index"].as_u64().unwrap_or(0) as usize;
        if index >= queue.len() {
            return false;
        }
        self.invalidate_continuation();
        self.clear_queue_collection();
        self.reset_queue_display();
        let queue_len = queue.len();
        *self.queue_original.borrow_mut() = queue.clone();
        *self.queue.borrow_mut() = queue;
        self.index.set(index);
        self.user_queue_end.set(
            (saved["user_queue_end"].as_u64().unwrap_or(index as u64) as usize).min(queue_len - 1),
        );
        *self.wave.borrow_mut() = saved["wave"].as_str().map(String::from);
        self.wave_buffer_revision.set(saved["wave_buffer_revision"].as_u64());
        *self.wave_buffer_request.borrow_mut() = saved["wave_buffer_request"].as_str().map(String::from);
        self.wave_mood.replace(saved["wave_mood"].clone());
        *self.wave_strict_policy.borrow_mut() = saved["wave_strict_policy"].clone();
        *self.queue_source.borrow_mut() = saved["source"].as_str().map(String::from);
        self.queue_context.set(Self::listening_context(saved["queue_context"].as_str()
            .or(saved["collection"].as_str()).unwrap_or("queue")));
        *self.queue_collection.borrow_mut() = saved["collection"].as_str().map(String::from);
        if startup {
            self.repeat.set(0);
            for _ in 0..saved["repeat"].as_u64().unwrap_or(0).min(2) {
                self.repeat_button.emit_clicked();
            }
        }
        // The persisted queue is already shuffled. Update the button without
        // invoking a fresh shuffle or moving the restored current occurrence.
        let shuffled = saved["shuffled"].as_bool().unwrap_or(false);
        self.shuffled.set(shuffled);
        self.shuffle_button.set_active(shuffled);
        if let Ok(original) = serde_json::from_value::<Vec<Track>>(saved["original"].clone()) {
            *self.queue_original.borrow_mut() = original;
        }
        let position = (!startup || settings::pref_bool("restore_track_position", true))
            .then(|| saved["position"].as_f64().unwrap_or(0.).max(0.));
        self.open_queue_entry(index, position, startup);
        true
    }

    pub(super) fn queue_is_visible(&self) -> bool {
        self.panel_stack.visible_child_name().as_deref() == Some("queue")
    }
    pub(super) fn select_panel(self: &Rc<Self>, name: &str) {
        let changed = self.panel_stack.visible_child_name().as_deref() != Some(name);
        if changed {
            let index_of = |name: &str| PANEL_TABS.iter().position(|item| *item == name).unwrap_or(0) as isize;
            let previous = self.panel_stack.visible_child_name();
            self.panel_stage.transition(
                motion::Transition::Lateral(index_of(name) - index_of(previous.as_deref().unwrap_or("now"))),
                self.motion_mode.get(),
            );
        }
        self.panel_stack.set_visible_child_name(name);
        self.show_details.set(Some(true));
        self.update_panels();
        if !changed && name == "queue" {
            self.open_queue_panel();
        } else if !changed && name == "history" {
            self.fill_history_panel();
        }
    }
    pub(super) fn enqueue(self: &Rc<Self>, track: Track, next: bool) -> bool {
        if settings::pref_bool("prevent_queue_duplicates", false)
            && self.queue.borrow().iter().skip(self.index.get()).any(|item| item.reference == track.reference)
        {
            self.notice("Этот трек уже есть в очереди", false);
            return false;
        }
        self.insert_in_queue(track, next);
        true
    }

    pub(super) fn insert_in_queue(self: &Rc<Self>, track: Track, next: bool) -> usize {
        let len = self.queue.borrow().len();
        let at = if self.current.borrow().is_none() {
            self.user_queue_end.set(len);
            if next { 0 } else { len }
        } else {
            let end = self.user_queue_end.get().max(self.index.get()).min(len - 1);
            self.user_queue_end.set(end + 1);
            if next { self.index.get() + 1 } else { end + 1 }
        };
        self.queue.borrow_mut().insert(at, track.clone());
        let mut original = self.queue_original.borrow_mut();
        let original_at = at.min(original.len());
        original.insert(original_at, track);
        drop(original);
        if self.queue_is_visible() {
            self.fill_queue_panel();
        }
        at
    }

    pub(super) fn remove_queue_entry(self: &Rc<Self>, index: usize) -> bool {
        let removed = self.remove_queue_position(index);
        if removed && self.queue_is_visible() {
            self.fill_queue_panel();
        }
        removed
    }

    fn remove_queue_position(&self, index: usize) -> bool {
        if (self.current.borrow().is_some() && index <= self.index.get())
            || index >= self.queue.borrow().len()
        {
            return false;
        }
        let removed = self.queue.borrow_mut().remove(index);
        if index <= self.user_queue_end.get() {
            self.user_queue_end.set(self.user_queue_end.get().saturating_sub(1));
        }
        let mut original = self.queue_original.borrow_mut();
        let same_source = |t: &Track| {
            t.reference == removed.reference && t.playback_ref == removed.playback_ref
                && t.require_full_audio == removed.require_full_audio
        };
        if original.get(index).is_some_and(same_source) {
            original.remove(index);
        } else if let Some(position) = original.iter().enumerate()
            .skip(if self.current.borrow().is_some() { self.index.get() + 1 } else { 0 })
            .find_map(|(position, t)| same_source(t).then_some(position))
        {
            original.remove(position);
        }
        drop(original);
        true
    }

    fn clear_manual_queue(self: &Rc<Self>) {
        let first = if self.current.borrow().is_some() { self.index.get() + 1 } else { 0 };
        let last = self.user_queue_end.get().min(self.queue.borrow().len().saturating_sub(1));
        for position in (first..=last).rev() {
            self.remove_queue_position(position);
        }
        self.fill_queue_panel();
    }
    // `to` is an insertion gap, so len is a valid target. Crossing the section
    // boundary adopts the destination section, preserving positional duplicates.
    pub(super) fn reorder_queue(self: &Rc<Self>, from: usize, to: usize) -> bool {
        let len = self.queue.borrow().len();
        let has_current = self.current.borrow().is_some();
        if (has_current && (from <= self.index.get() || to <= self.index.get()))
            || from >= len || to > len
        {
            return false;
        }
        let original_end = self.user_queue_end.get();
        let end = original_end.max(self.index.get());
        let was_user = from <= end;
        let destination_user = to <= end + 1;
        let mut queue = self.queue.borrow_mut();
        let t = queue.remove(from);
        let target = if from < to { to - 1 } else { to };
        queue.insert(target, t);
        self.user_queue_end.set(match (has_current, was_user, destination_user) {
            (true, true, false) => end.saturating_sub(1),
            (true, false, true) => end + 1,
            _ => original_end,
        });
        *self.queue_original.borrow_mut() = queue.clone();
        drop(queue);
        self.shuffle_button.set_active(false);
        self.fill_queue_panel();
        true
    }
    pub(super) fn install_queue_drag(self: &Rc<Self>) {
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let moving = Rc::new(Cell::new(None::<(usize, usize)>));
        let origin = Rc::new(Cell::new(0.));
        // Selectable labels claim the press before the parent can see motion.
        // Own the sequence here and activate the link only on a short release.
        let link = Rc::new(RefCell::new(None));
        let pressed = link.clone();
        let state = moving.clone();
        let y_origin = origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |g, x, y| {
            let Some(u) = weak.upgrade() else {
                return;
            };
            state.set(None);
            pressed.borrow_mut().take();
            let target = u.queue_panel.pick(x, y, gtk::PickFlags::DEFAULT);
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            let bounds = u.queue_panel.compute_bounds(&u.window);
            let x = x + bounds.as_ref().map(|b| b.x() as f64).unwrap_or(0.);
            let y = y + bounds.as_ref().map(|b| b.y() as f64).unwrap_or(0.);
            if u.queue_is_visible() && u.panel_revealer.reveals_child() {
                let rows = queue_positions(&u.queue_panel.clone().upcast(), &u.window);
                if let Some(row) = rows.iter().find(|r| {
                    let rx = r["x"].as_f64().unwrap_or(0.);
                    let ry = r["y"].as_f64().unwrap_or(0.);
                    x >= rx
                        && x < rx + r["width"].as_f64().unwrap_or(0.) - 40.
                        && y >= ry
                        && y < ry + r["height"].as_f64().unwrap_or(0.)
                }) {
                    let from = row["index"].as_u64().unwrap_or(0) as usize;
                    if from > u.index.get() || u.current.borrow().is_none() {
                        if let Some(label) = target.filter(|w| w.has_css_class("queue-link"))
                            && let Some(at) = u.queue_panel.compute_point(&label, &point)
                        {
                            g.set_state(gtk::EventSequenceState::Claimed);
                            if label.has_css_class("media-link")
                                && search::click_inside(&label, at.x() as f64, at.y() as f64)
                            {
                                pressed.replace(Some((label.downgrade(), at)));
                            }
                        }
                        y_origin.set(y);
                        state.set(Some((from, from)));
                        return;
                    }
                }
            }
            g.set_state(gtk::EventSequenceState::Denied);
        });
        let state = moving.clone();
        let weak = Rc::downgrade(self);
        let active = link.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            if dx.abs() >= 5. || dy.abs() >= 5. {
                active.borrow_mut().take();
            }
            let (Some(u), Some((from, _))) = (weak.upgrade(), state.get()) else {
                return;
            };
            if dy.abs() < 5. {
                return;
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let pointer = origin.get() + dy;
            let rows = queue_positions(&u.queue_panel.clone().upcast(), &u.window);
            let display_end = u.queue_display_end();
            let gap = rows
                .iter()
                .find_map(|r| {
                    if pointer < r["y"].as_f64()? + r["height"].as_f64()? / 2. {
                        r["index"].as_u64().map(|i| i as usize)
                    } else {
                        None
                    }
                })
                .unwrap_or(display_end)
                .max(if u.current.borrow().is_some() { u.index.get() + 1 } else { 0 });
            state.set(Some((from, gap)));
            mark_insertion(
                &u.queue_panel.clone().upcast(),
                Some(gap),
                display_end,
            );
        });
        let cancel_state=moving.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, dx, dy| {
            if let Some(u) = weak.upgrade() {
                mark_insertion(&u.queue_panel.clone().upcast(), None, 0);
                if let Some((from, to)) = moving.take() {
                    if dy.abs() >= 5. {
                        u.reorder_queue(from, to);
                    } else if dx.abs() < 5.
                        && let Some((weak, at)) = link.borrow_mut().take()
                        && let Some(label) = weak.upgrade()
                        && search::click_inside(&label, at.x() as f64 + dx, at.y() as f64 + dy)
                        && let Some(track) = { u.queue.borrow().get(from).cloned() }
                    {
                        u.capture_navigation_source(&label);
                        if label.widget_name() == "queue-track-artist" {
                            u.open_artist(&track);
                        } else {
                            u.open_album_from(&track, false);
                        }
                    }
                }
            }
        });
        let keys=gtk::EventControllerKey::new();keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak=Rc::downgrade(self);let cancel_drag=drag.clone();
        keys.connect_key_pressed(move |_,key,_,_|{
            if key==gdk::Key::Escape && cancel_state.take().is_some() {
                cancel_drag.reset();
                if let Some(u)=weak.upgrade(){mark_insertion(&u.queue_panel.clone().upcast(),None,0);}
                glib::Propagation::Stop
            }else{glib::Propagation::Proceed}
        });
        self.window.add_controller(keys);
        self.queue_panel.add_controller(drag);
    }
    pub(super) fn prepare_queue_viewport(self: &Rc<Self>) {
        let owner = Rc::downgrade(self);
        self.panel_stage.after_paint(move || {
            if let Some(ui) = owner.upgrade()
                && ui.queue_first_limit.get().is_some()
                && !ui.queue_is_visible()
            {
                ui.fill_queue_panel();
            }
        });
    }

    pub(super) fn open_queue_panel(self: &Rc<Self>) {
        self.fill_queue_panel();
        if self.queue_first_limit.get().is_none() || self.queue_filling.replace(true) {
            return;
        }
        let owner = Rc::downgrade(self);
        self.panel_stage.after_paint(move || {
            glib::timeout_add_local(Duration::from_millis(24), move || {
                let Some(ui) = owner.upgrade() else { return glib::ControlFlow::Break };
                if !ui.queue_is_visible() {
                    ui.queue_filling.set(false);
                    return glib::ControlFlow::Break;
                }
                if let Some(limit) = ui.queue_first_limit.get() {
                    ui.queue_first_limit.set(Some(limit + QUEUE_BATCH));
                    ui.fill_queue_panel();
                }
                if ui.queue_first_limit.get().is_some() {
                    glib::ControlFlow::Continue
                } else {
                    ui.queue_filling.set(false);
                    glib::ControlFlow::Break
                }
            });
        });
    }

    pub(super) fn fill_queue_panel(self: &Rc<Self>) {
        let grouped = read_pref("queue_layout").as_u64() == Some(1);
        let start = self.index.get();
        let presentation = QueuePresentation {
            grouped,
            current: start,
            has_current: self.current.borrow().is_some(),
            manual_end: self.user_queue_end.get(),
            source: self.queue_source.borrow().clone(),
        };
        let presentation_changed = self.queue_presentation.borrow().as_ref() != Some(&presentation);
        if presentation_changed {
            self.queue_presentation.replace(Some(presentation));
            if grouped {
                self.queue_panel.add_css_class("grouped-queue");
            } else {
                self.queue_panel.remove_css_class("grouped-queue");
            }
        }

        let display_end = self.queue_display_end();
        let end = self.queue_first_limit.get().map_or(display_end, |limit| display_end.min(start + limit));
        if end == display_end && self.queue_is_visible() {
            self.queue_first_limit.set(None);
        }
        let queue = self.queue.borrow();
        let count = end.saturating_sub(start) + usize::from(end == display_end && end < queue.len());
        let model = self.queue_model.borrow().as_ref().unwrap().clone();
        let old_count = model.n_items() as usize;
        let matches = |old: usize, new: usize| {
            let item = model.item(old as u32).and_downcast::<glib::BoxedAnyObject>().unwrap();
            match &*item.borrow::<QueueRow>() {
                QueueRow::Track(index, track) => start + new < end && *index == start + new && track == &queue[*index],
                QueueRow::LoadMore => start + new == end,
            }
        };
        let common = old_count.min(count);
        let prefix = (0..common).take_while(|&i| matches(i, i)).count();
        let suffix = (0..common - prefix)
            .take_while(|&i| matches(old_count - i - 1, count - i - 1)).count();
        let replacements: Vec<_> = (start + prefix..start + count - suffix).map(|index| {
            let row = if index < end { QueueRow::Track(index, queue[index].clone()) } else { QueueRow::LoadMore };
            glib::BoxedAnyObject::new(row)
        }).collect();
        drop(queue);
        let removed = old_count - prefix - suffix;
        if removed != 0 || !replacements.is_empty() {
            model.splice(prefix as u32, removed as u32, &replacements);
        }
        if presentation_changed {
            self.refresh_queue_boundaries(self.queue_panel.upcast_ref());
        }
    }

    pub(super) fn install_queue_list(self: &Rc<Self>) {
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        self.queue_model.replace(Some(model.clone()));
        let selection = gtk::NoSelection::new(Some(model));
        let factory = gtk::SignalListItemFactory::new();
        let weak_u = Rc::downgrade(self);
        factory.connect_setup(move |_, obj| {
            let Some(u) = weak_u.upgrade() else { return };
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let group = vbox(0);
            let heading = hbox(8);
            heading.add_css_class("queue-section");
            heading.set_widget_name("queue-section-header");
            heading.set_visible(false);
            let section = label("", "queue-section-title");
            section.set_can_target(false);
            section.set_ellipsize(gtk::pango::EllipsizeMode::End);
            section.set_hexpand(true);
            heading.append(&section);
            let clear = button("Очистить", None, "flat queue-clear");
            let weak_ui = Rc::downgrade(&u);
            clear.connect_clicked(move |_| {
                let Some(ui) = weak_ui.upgrade() else { return };
                ui.clear_manual_queue()
            });
            heading.append(&clear);
            group.append(&heading);
            let row = hbox(12);
            row.add_css_class("queue-row");
            let play = gtk::GestureClick::new();
            play.set_button(gdk::BUTTON_PRIMARY);
            let owner = Rc::downgrade(&u);
            let row_item = item.downgrade();
            play.connect_pressed(move |gesture, count, x, y| {
                if count != 2 || !gesture.widget().is_some_and(|widget| widget.contains(x, y)) {
                    return;
                }
                let Some(ui) = owner.upgrade() else { return };
                let Some(object) = row_item.upgrade().and_then(|item| item.item())
                    .and_downcast::<glib::BoxedAnyObject>() else { return };
                if let QueueRow::Track(index, _) = *object.borrow::<QueueRow>() {
                    ui.select_queue_index(index);
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
            });
            row.add_controller(play);
            row.set_focusable(true);
            let keys = gtk::EventControllerKey::new();
            let owner = Rc::downgrade(&u);
            let row_item = item.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                if !matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
                    return glib::Propagation::Proceed;
                }
                let Some(ui) = owner.upgrade() else { return glib::Propagation::Proceed };
                let Some(object) = row_item.upgrade().and_then(|item| item.item())
                    .and_downcast::<glib::BoxedAnyObject>() else { return glib::Propagation::Proceed };
                if let QueueRow::Track(index, _) = *object.borrow::<QueueRow>() {
                    ui.select_queue_index(index);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            row.add_controller(keys);
            let picture = gtk::Picture::new();
            picture.set_can_shrink(true);
            picture.set_size_request(48, 48);
            picture.set_content_fit(gtk::ContentFit::Cover);
            row.append(&cover_frame(&picture, 48));
            let texts = vbox(4);
            texts.set_hexpand(true);
            texts.set_valign(gtk::Align::Center);
            let title = label("", "track-title");
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title.add_css_class("queue-link");
            title.set_widget_name("queue-track-title");
            let weak = item.downgrade();
            u.link_track_title(&title, move || queue_track(&weak));
            let artist = label("", "small muted");
            artist.add_css_class("queue-link");
            artist.set_widget_name("queue-track-artist");
            artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let weak = item.downgrade();
            u.link_track_field(&artist, move || queue_track(&weak), true);
            texts.append(&title);
            texts.append(&artist);
            row.append(&texts);
            let remove = icon_button("window-close-symbolic", "Убрать из очереди", "flat");
            row.append(&remove);
            let weak = item.downgrade();
            let weak_ui = Rc::downgrade(&u);
            remove.connect_clicked(move |_| {
                let Some(ui) = weak_ui.upgrade() else { return };
                if let Some(item) = weak.upgrade() {
                    if let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() {
                        if let QueueRow::Track(index, _) = *obj.borrow::<QueueRow>() {
                            ui.remove_queue_entry(index);
                        }
                    }
                }
            });
            let context = gtk::GestureClick::new();
            context.set_button(3);
            context.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = item.downgrade();
            let weak_ui = Rc::downgrade(&u);
            context.connect_pressed(move |g, _, x, y| {
                let Some(ui) = weak_ui.upgrade() else { return };
                if let Some(item) = weak.upgrade() {
                    if let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() {
                        if let QueueRow::Track(index, track) = &*obj.borrow::<QueueRow>()
                            && let Some(w) = g.widget()
                        {
                            g.set_state(gtk::EventSequenceState::Claimed);
                            ui.context_item(Item::Track(track.clone()), *index, &w, x, y);
                        }
                    }
                }
            });
            row.add_controller(context);
            let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
            let weak = item.downgrade();
            let weak_ui = Rc::downgrade(&u);
            drop.connect_drop(move |target, value, _, y| {
                let Some(ui) = weak_ui.upgrade() else { return false };
                let Ok(value) = value.get::<String>() else {
                    return false;
                };
                let Some(from) = value.strip_prefix("queue:").and_then(|s| s.parse().ok()) else {
                    return false;
                };
                let Some(item) = weak.upgrade() else {
                    return false;
                };
                let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return false;
                };
                let QueueRow::Track(to, _) = *obj.borrow::<QueueRow>() else {
                    return false;
                };
                let after = target.widget().is_some_and(|w| y > w.height() as f64 / 2.);
                ui.reorder_queue(from, to + usize::from(after))
            });
            drop.connect_motion(|target, _, y| {
                if let Some(w) = target.widget() {
                    w.remove_css_class("insert-before");
                    w.remove_css_class("insert-after");
                    w.add_css_class(if y < w.height() as f64 / 2. {
                        "insert-before"
                    } else {
                        "insert-after"
                    });
                }
                gdk::DragAction::MOVE
            });
            drop.connect_leave(|target| {
                if let Some(w) = target.widget() {
                    w.remove_css_class("insert-before");
                    w.remove_css_class("insert-after");
                }
            });
            row.add_controller(drop);
            group.append(&row);
            item.set_child(Some(&group));
        });
        let weak_u = Rc::downgrade(self);
        factory.connect_bind(move |_, obj| {
            let Some(u) = weak_u.upgrade() else { return };
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let data = obj.borrow::<QueueRow>();
            let group = item.child().and_downcast::<gtk::Box>().unwrap();
            let row = child(group.upcast_ref(), 1);
            let is_track = matches!(*data, QueueRow::Track(..));
            item.set_activatable(false);
            row.set_visible(is_track);
            let more = row.next_sibling();
            if let Some(more) = &more {
                more.set_visible(!is_track);
            }
            let QueueRow::Track(index, track) = &*data else {
                child(group.upcast_ref(), 0).set_visible(false);
                row.set_widget_name("queue-track-hidden");
                if more.is_none() {
                    let more = button("Показать ещё", None, "tonal");
                    more.set_widget_name("queue-load-more");
                    more.set_halign(gtk::Align::Center);
                    more.set_margin_top(8);
                    more.set_margin_bottom(8);
                    let ui = Rc::downgrade(&u);
                    more.connect_clicked(move |_| {
                        if let Some(ui) = ui.upgrade() {
                            let extra = ui.queue_extra_rows.get()
                                .saturating_add(settings::queue_display_limit());
                            ui.queue_extra_rows.set(extra);
                            ui.fill_queue_panel();
                        }
                    });
                    group.append(&more);
                }
                return;
            };
            row.set_widget_name(&format!("queue-row-{index}"));
            let explanation = track.offer.as_ref().and_then(|offer| offer["explanation"].as_array())
                .map(|reasons| reasons.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" · "));
            row.set_tooltip_text(explanation.as_deref().filter(|value| !value.is_empty()));
            if track.offer.is_some() {
                let (owner, row, track) = (Rc::downgrade(&u), row.downgrade(), track.clone());
                let index = *index;
                glib::idle_add_local_once(move || {
                    let (Some(ui), Some(row)) = (owner.upgrade(), row.upgrade()) else { return };
                    let Some(scroll) = ui.queue_panel.first_child().and_downcast::<gtk::ScrolledWindow>() else { return };
                    if ui.queue_is_visible() && row.is_mapped()
                        && row.widget_name() == format!("queue-row-{index}")
                        && ui.queue.borrow().get(index).is_some_and(|t| t.offer == track.offer)
                        && row.compute_bounds(&scroll).is_some_and(|rect| rect.y() >= 0.
                            && rect.y() + rect.height() <= scroll.height() as f32)
                    {
                        ui.observe_offer("exposure", &track);
                    }
                });
            }
            u.update_queue_boundary(&row, *index);
            let frame = child(&row, 0);
            let picture = frame
                .downcast::<gtk::Overlay>()
                .unwrap()
                .last_child()
                .unwrap()
                .downcast::<gtk::Picture>()
                .unwrap();

            let texts = child(&row, 1);
            child(&texts, 0)
                .downcast::<gtk::Label>()
                .unwrap()
                .set_text(&track.title);
            let artist = child(&texts, 1).downcast::<gtk::Label>().unwrap();
            artist.set_text(&track.artist);
            artist.set_visible(!track.artist.is_empty());
            // Rebinding a moved row must not show a blank frame before the next viewport flush.
            // Use the in-memory texture synchronously, deferring only actual misses.
            u.bind_queue_cover(&track.cover(), &picture);
        });
        let list = gtk::ListView::new(Some(selection), Some(factory));
        list.add_css_class("queue-list");
        list.set_single_click_activate(false);
        // Activate from the actual track row below its section header.
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        self.queue_panel.append(&scroll);
    }

    pub(super) fn queue_display_test_state(&self, value: &mut Value) {
        let model = self.queue_model.borrow();
        if let Some(model) = model.as_ref() {
            let count = model.n_items();
            let has_more = count.checked_sub(1)
                .and_then(|last| model.item(last))
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|last| matches!(*last.borrow::<QueueRow>(), QueueRow::LoadMore));
            value["queue_rendered"] = json!(count - u32::from(has_more));
            value["queue_has_more"] = json!(has_more);
        }
        if let Some(scroll) = self.queue_panel.first_child()
            && let Some(viewport) = scroll.compute_bounds(&self.window)
        {
            value["queue_scroll_rect"] = json!((viewport.x(), viewport.y(), viewport.width(), viewport.height()));
            let more = settings::test_widget("queue-load-more")
                .and_then(|button| button.compute_bounds(&self.window));
            if let Some(rect) = more
                && rect.y() >= viewport.y()
                && rect.y() + rect.height() <= viewport.y() + viewport.height()
            {
                value["queue_load_more_rect"] = json!((rect.x(), rect.y(), rect.width(), rect.height()));
            }
        }
    }

    fn update_queue_boundary(&self, row: &gtk::Widget, index: usize) {
        let grouped = self.queue_panel.has_css_class("grouped-queue");
        let current = self.index.get();
        let manual_end = self.user_queue_end.get();
        let has_current = self.current.borrow().is_some();
        let source_start = has_current && index == manual_end.max(current) + 1;
        let manual_start = if has_current { index == current + 1 && index <= manual_end } else { index == 0 };
        let now = has_current && index == current;
        if now {
            row.add_css_class("playing");
        } else {
            row.remove_css_class("playing");
        }
        child(row, 2).set_visible(!now);
        if !grouped && manual_end > current && source_start {
            row.add_css_class("source-start");
        } else {
            row.remove_css_class("source-start");
        }
        let heading = child(&row.parent().unwrap(), 0);
        heading.set_visible(grouped && (now || manual_start || source_start));
        let title = child(&heading, 0).downcast::<gtk::Label>().unwrap();
        let source = self.queue_source.borrow();
        title.set_text(if now {
            "Сейчас играет"
        } else if manual_start {
            "Далее в очереди"
        } else {
            source.as_deref().unwrap_or("Далее из списка")
        });
        child(&heading, 1).set_visible(manual_start);
        child(&heading, 1).set_widget_name(if manual_start && grouped { "queue-clear" } else { "queue-clear-hidden" });
    }

    fn refresh_queue_boundaries(&self, widget: &gtk::Widget) {
        if let Some(index) = widget.widget_name().strip_prefix("queue-row-")
            .and_then(|name| name.parse().ok())
        {
            self.update_queue_boundary(widget, index);
        }
        let mut child = widget.first_child();
        while let Some(row) = child {
            self.refresh_queue_boundaries(&row);
            child = row.next_sibling();
        }
    }
    pub(super) fn fill_history_panel(self: &Rc<Self>) {
        if self.history_model.borrow().is_some() {
            self.fill_remaining_history();
            return;
        }
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let rows: Vec<_> = self.played_history.borrow().iter().take(PANEL_FIRST_ROWS).cloned()
            .map(glib::BoxedAnyObject::new).collect();
        model.splice(0, 0, &rows);
        self.history_model.replace(Some(model.clone()));
        let factory = gtk::SignalListItemFactory::new();
        let owner = Rc::downgrade(self);
        factory.connect_setup(move |_, object| {
            let Some(ui) = owner.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            item.set_activatable(false);
            item.set_selectable(false);
            let button = gtk::Button::new();
            button.add_css_class("queue-track");
            let row = hbox(8);
            let picture = gtk::Picture::new();
            picture.set_size_request(44, 44);
            picture.set_can_shrink(true);
            picture.set_content_fit(gtk::ContentFit::Cover);
            row.append(&cover_frame(&picture, 44));
            let texts = vbox(2);
            texts.set_hexpand(true);
            let title = label("", "track-title");
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let binding = item.downgrade();
            title.set_widget_name("history-track-title");
            ui.link_track_title(&title, move || history_track(&binding));
            texts.append(&title);
            let binding = item.downgrade();
            let metadata = ui.metadata_line(move || history_track(&binding));
            child(metadata.upcast_ref(), 0).set_widget_name("history-track-artist");
            child(metadata.upcast_ref(), 2).set_widget_name("history-track-album");
            texts.append(&metadata);
            row.append(&texts);
            button.set_child(Some(&row));
            let context = gtk::GestureClick::new();
            context.set_button(3);
            context.set_propagation_phase(gtk::PropagationPhase::Capture);
            let owner = Rc::downgrade(&ui);
            let binding = item.downgrade();
            context.connect_pressed(move |gesture, _, x, y| {
                if let (Some(ui), Some(track), Some(widget)) =
                    (owner.upgrade(), history_track(&binding), gesture.widget())
                {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    ui.context_item(Item::Track(track), 0, &widget, x, y);
                }
            });
            button.add_controller(context);
            let owner = Rc::downgrade(&ui);
            let binding = item.downgrade();
            button.connect_clicked(move |_| {
                if let (Some(ui), Some(track)) = (owner.upgrade(), history_track(&binding)) {
                    ui.invalidate_continuation();
                    ui.leave_wave();
                    ui.set_queue_source("История");
                    ui.user_queue_end.set(0);
                    ui.queue_original.replace(vec![track.clone()]);
                    ui.queue.replace(vec![track]);
                    ui.play_index(0);
                }
            });
            item.set_child(Some(&button));
        });
        let owner = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let Some(ui) = owner.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(data) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
            let track = data.borrow::<Track>();
            let button = item.child().and_downcast::<gtk::Button>().unwrap();
            let row = button.child().unwrap();
            let picture = child(&row, 0).last_child().and_downcast::<gtk::Picture>().unwrap();
            let texts = child(&row, 1);
            child(&texts, 0).downcast::<gtk::Label>().unwrap().set_text(&track.title);
            let metadata = child(&texts, 1).downcast::<gtk::Box>().unwrap();
            set_metadata_line(&metadata, &track.artist, track.album_title.as_deref().unwrap_or(""));
            ui.load_cover("", &picture);
            let cover = track.cover();
            if !cover.is_empty() {
                ui.defer_cover(&cover, &picture);
            }
        });
        let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model))), Some(factory));
        list.add_css_class("history-list");
        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        self.history_panel.append(&scroll);
        let empty = label("Пока нет прослушиваний", "muted");
        empty.set_valign(gtk::Align::Start);
        self.history_panel.append(&empty);
        self.update_history_empty_state();
        self.fill_remaining_history();
    }

    fn fill_remaining_history(self: &Rc<Self>) {
        let Some(model) = self.history_model.borrow().clone() else { return };
        if model.n_items() as usize >= self.played_history.borrow().len() || self.history_filling.replace(true) {
            return;
        }
        let owner = Rc::downgrade(self);
        self.panel_stage.after_paint(move || {
            glib::timeout_add_local(Duration::from_millis(24), move || {
                let Some(ui) = owner.upgrade() else { return glib::ControlFlow::Break };
                let start = model.n_items() as usize;
                let history = ui.played_history.borrow();
                let total = history.len();
                if ui.panel_stack.visible_child_name().as_deref() != Some("history") || start >= total {
                    ui.history_filling.set(false);
                    return glib::ControlFlow::Break;
                }
                let rows: Vec<_> = history.iter().skip(start).take(HISTORY_BATCH).cloned()
                    .map(glib::BoxedAnyObject::new).collect();
                drop(history);
                model.splice(start as u32, 0, &rows);
                if start + rows.len() == total {
                    ui.history_filling.set(false);
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    fn update_history_empty_state(&self) {
        let empty = self.played_history.borrow().is_empty();
        self.history_panel.first_child().unwrap().set_visible(!empty);
        self.history_panel.last_child().unwrap().set_visible(empty);
    }

    pub(super) fn set_played_history(self: &Rc<Self>, tracks: VecDeque<Track>) {
        if *self.played_history.borrow() == tracks {
            return;
        }
        self.played_history.replace(tracks);
        let model = self.history_model.borrow().clone();
        if let Some(model) = model {
            let limit = (model.n_items() as usize).max(PANEL_FIRST_ROWS);
            let rows: Vec<_> = self.played_history.borrow().iter().take(limit).cloned()
                .map(glib::BoxedAnyObject::new).collect();
            model.splice(0, model.n_items(), &rows);
            self.update_history_empty_state();
            if self.panel_stack.visible_child_name().as_deref() == Some("history") {
                self.fill_remaining_history();
            }
        }
    }

    pub(super) fn record_played_track(&self, track: Track) {
        let mut history = self.played_history.borrow_mut();
        history.push_front(track.clone());
        history.truncate(100);
        drop(history);
        if let Some(model) = self.history_model.borrow().as_ref() {
            model.insert(0, &glib::BoxedAnyObject::new(track));
            if model.n_items() > 100 {
                model.remove(100);
            }
            if model.n_items() == 1 {
                self.update_history_empty_state();
            }
        }
    }

    pub(super) fn activate_or_toggle(self: &Rc<Self>, index: usize) {
        let is_current=self.items.borrow().get(index).is_some_and(|i|matches!(i,Item::Track(t) if self.current.borrow().as_ref().is_some_and(|c|c.reference==t.reference)));
        if is_current {
            self.toggle_play()
        } else {
            self.activate(index);
        }
    }
    pub(super) fn refresh_track_rows(&self) {
        self.refresh_track_rows_for(self.track_row_playback());
    }

    pub(super) fn track_row_playback(&self) -> material::RowPlayback {
        let playing = !self.player.flag("idle-active") && !self.player.flag("pause");
        self.track_row_playback_for(playing, self.player.loading())
    }

    pub(super) fn track_row_playback_for(&self, playing: bool, loading: bool) -> material::RowPlayback {
        use material::RowPlayback;
        match self.source_request.paused() {
            Some(false) => RowPlayback::Loading,
            Some(true) => RowPlayback::Idle,
            None if loading => RowPlayback::Loading,
            None if playing => RowPlayback::Playing,
            None => RowPlayback::Idle,
        }
    }

    pub(super) fn refresh_track_rows_for(&self, state: material::RowPlayback) {
        use material::RowPlayback;
        let track = self.current.borrow();
        let current = track.as_ref().map(|t| t.reference.as_str());
        if self.row_state.borrow().as_ref().is_some_and(|(reference, previous)| {
            reference.as_deref() == current && *previous == state
        }) {
            return;
        }
        *self.row_state.borrow_mut() = Some((current.map(str::to_owned), state));
        self.active_rows.borrow_mut().retain(|weak| {
            let Some(item) = weak.upgrade() else {
                return false;
            };
            let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return true;
            };
            let Some(row) = item.child() else {
                return true;
            };
            let data = obj.borrow::<Item>();
            let Item::Track(track) = &*data else {
                return true;
            };
            let active = Some(track.reference.as_str()) == current;
            if active {
                row.add_css_class("playing")
            } else {
                row.remove_css_class("playing")
            }
            if let Ok(button) = child(&row, 0).downcast::<gtk::Button>() {
                material::set_row_playback(&button, if active { state } else { RowPlayback::Idle });
            }
            true
        });
        self.static_row_plays.borrow_mut().retain(|(widget, reference)| {
            let Some(button) = widget.upgrade() else { return false };
            let active = Some(reference.as_str()) == current;
            material::set_row_playback(&button, if active { state } else { RowPlayback::Idle });
            true
        });
    }
}

fn mark_insertion(widget: &gtk::Widget, gap: Option<usize>, len: usize) {
    widget.remove_css_class("insert-before");
    widget.remove_css_class("insert-after");
    if let Some(index) = widget
        .widget_name()
        .strip_prefix("queue-row-")
        .and_then(|s| s.parse::<usize>().ok())
    {
        if gap == Some(index) {
            widget.add_css_class("insert-before");
        }
        if gap == Some(len) && index + 1 == len {
            widget.add_css_class("insert-after");
        }
    }
    let mut current = widget.first_child();
    while let Some(child) = current {
        mark_insertion(&child, gap, len);
        current = child.next_sibling();
    }
}

impl Ui {
    pub(super) fn receive_recent(self: &Rc<Self>, result: Result<Value, String>) {
        if let Ok(v) = result {
            self.set_played_history(api::tracks(&v["tracks"]).into_iter().take(100).collect());
        }
    }
}

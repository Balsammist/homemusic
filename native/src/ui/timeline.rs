//! The drawable fraction is independent of the pipeline clock and GTK input range.
use super::*;

const SEEK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Timeline {
    pub(super) fraction: Rc<Cell<f64>>,
    pub(super) canvas: gtk::DrawingArea,
    duration: Cell<f64>,
    sample: Cell<f64>,
    pending: Cell<Option<(f64, Instant)>>,
    preview: Cell<Option<f64>>,
    tween: Cell<Option<(f64, Instant)>>,
    seek_in_flight: Cell<bool>,
    running: Cell<bool>,
    label_seconds: Cell<(u64, u64)>,
}

impl Timeline {
    fn transition(&self) {
        self.tween.set(Some((self.fraction.get(), Instant::now())));
    }

    fn sample(&self, confirmed: Option<f64>) -> f64 {
        if let Some((requested, expires)) = self.pending.get() {
            if let Some(value) = confirmed.filter(|value| (value - requested).abs() < 0.35) {
                self.pending.set(None);
                self.sample.set(value);
            } else if Instant::now() < expires {
                return self.preview.get().unwrap_or(requested);
            } else {
                self.pending.set(None);
                if let Some(confirmed) = confirmed {
                    self.sample.set(confirmed);
                }
                self.transition();
            }
        }
        if let Some(confirmed) = confirmed {
            self.sample.set(self.sample.get().max(confirmed));
        }
        self.preview.get().unwrap_or(self.sample.get())
    }
}

impl Ui {
    pub(super) fn install_seek(self: &Rc<Self>) {
        // GtkRange also emits change-value for wheel and smooth scroll events.
        // Consume those before the default handler while keeping keyboard steps.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll.connect_scroll(|_, _, _| glib::Propagation::Stop);
        self.seek.add_controller(scroll);

        let weak = Rc::downgrade(self);
        self.seek.connect_change_value(move |_, _, position| {
            if let Some(ui) = weak.upgrade() {
                ui.seek_to(position);
            }
            glib::Propagation::Stop
        });

        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let origin = Rc::new(Cell::new(None::<(f64, u64)>));
        let weak = Rc::downgrade(self);
        let start = origin.clone();
        drag.connect_drag_begin(move |gesture, x, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(ui) = weak.upgrade() {
                start.set(Some((x, ui.source_request.generation())));
                ui.seek.grab_focus();
                if material::is_wavy(material::Bar::Progress) {
                    ui.timeline.preview.set(Some(ui.seek_coordinate(x)));
                    ui.timeline.transition();
                    ui.show_timeline();
                }
            }
        });
        let weak = Rc::downgrade(self);
        let start = origin.clone();
        drag.connect_drag_update(move |_, dx, _| {
            if let (Some(ui), Some((x, generation))) = (weak.upgrade(), start.get())
                && generation == ui.source_request.generation()
                && (dx.abs() >= 3. || ui.timeline.preview.get().is_some())
            {
                ui.timeline.preview.set(Some(ui.seek_coordinate(x + dx)));
                ui.show_timeline();
            }
        });
        let weak = Rc::downgrade(self);
        let start = origin.clone();
        drag.connect_drag_end(move |_, dx, _| {
            if let (Some(ui), Some((x, generation))) = (weak.upgrade(), start.take())
                && generation == ui.source_request.generation()
            {
                ui.timeline.preview.set(None);
                ui.seek_to(ui.seek_coordinate(x + dx));
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            origin.set(None);
            if let Some(ui) = weak.upgrade() {
                ui.timeline.preview.set(None);
                ui.timeline.transition();
                ui.show_timeline();
            }
        });
        self.seek.add_controller(drag);
    }

    fn seek_coordinate(&self, x: f64) -> f64 {
        material::fraction(&self.timeline.canvas, &self.seek, x, material::Bar::Progress)
            * self.timeline.duration.get()
    }

    pub(super) fn seek_to(self: &Rc<Self>, position: f64) -> bool {
        let duration = self.timeline.duration.get();
        if !position.is_finite() {
            return false;
        }
        let position = position.clamp(0., duration);
        if self.source_request.paused().is_some()
            || duration <= 0.
            || !self
                .player
                .command(&["seek", &position.to_string(), "absolute"])
        {
            self.show_timeline();
            return false;
        }
        self.preview_transport_revision.set(self.preview_transport_revision.get().wrapping_add(1));
        self.source_request.clear_position();
        self.timeline
            .pending
            .set(Some((position, Instant::now() + SEEK_TIMEOUT)));
        self.timeline.seek_in_flight.set(true);
        self.timeline.transition();
        self.show_timeline();
        true
    }

    pub(super) fn reset_timeline(self: &Rc<Self>, duration: f64, position: f64) {
        self.timeline.duration.set(duration.max(0.));
        self.timeline.sample.set(position.max(0.));
        self.timeline.pending.set(None);
        self.timeline.preview.set(None);
        self.timeline.seek_in_flight.set(false);
        self.timeline.tween.set(None);
        self.show_timeline();
    }

    pub(super) fn position_to_restore(&self) -> f64 {
        self.source_request.position()
            .or_else(|| self.timeline.pending.get().map(|(position, _)| position))
            .or_else(|| self.player.position())
            .unwrap_or(self.timeline.sample.get())
    }

    pub(super) fn timeline_duration(&self) -> f64 {
        self.timeline.duration.get()
    }

    pub(super) fn update_timeline_duration(&self, duration: f64) {
        if duration > 0. && (self.timeline.duration.get() - duration).abs() >= 0.01 {
            self.timeline.duration.set(duration);
            self.timeline.transition();
        }
    }

    fn render_timeline(self: &Rc<Self>) -> bool {
        let timeline = &self.timeline;
        let idle = self.player.flag("idle-active");
        let playing = !idle && !self.player.flag("pause");
        let dragging = timeline.preview.get().is_some();
        let loading = self.player.loading();
        self.refresh_track_rows_for(self.track_row_playback_for(playing, loading));
        if !loading && timeline.pending.get().is_none() && timeline.tween.get().is_none() {
            timeline.seek_in_flight.set(false);
        }
        let seeking = dragging || timeline.seek_in_flight.get();
        let wave_animating = material::repaint_wave(
            self,
            playing && (!loading || seeking),
            playing && !loading,
            dragging,
            glib::monotonic_time(),
        );
        let confirmed = if idle || self.source_request.position().is_some() {
            None
        } else {
            self.player.position()
        };
        // The pipeline can start between the slower playback-accounting ticks.
        // Only a real position can confirm playback, never a drag or seek preview.
        if playing && !seeking && confirmed.is_some_and(|time| time > 0.)
            && !self.playing.replace(true)
        {
            self.update_play_control();
            self.now_lyrics.set_playing(!loading);
        }
        let position = timeline.sample(confirmed);
        let duration = timeline.duration.get();
        if self.now_lyrics.widget().is_visible() {
            self.now_lyrics.update(position);
        }
        let home_wave = self.home_wave.get();
        let wave_playing = playing && !loading && self.personal_wave_active();
        let wave_motion = self.motion_mode.get() != 0
            && gtk::Settings::default().is_some_and(|settings| settings.is_gtk_enable_animations());
        let wave_visualizing = wave_playing && wave_motion
            && home_wave.is_some_and(|wave| wave.widget.is_mapped());
        let spectrum = self.player.spectrum(wave_visualizing || self.now_lyrics.visualizing());
        self.now_lyrics.set_spectrum(spectrum, duration);
        let home_animating = home_wave.is_some_and(|wave| wave.update(self, wave_playing, wave_motion, spectrum));
        let target = (position / duration.max(0.001)).clamp(0., 1.);
        let next = if let Some((start, since)) = timeline.tween.get() {
            let mode = self.motion_mode.get();
            let animations = gtk::Settings::default().is_some_and(|s| s.is_gtk_enable_animations());
            let ms = if mode == 2 { 220. } else { 160. };
            let progress = (since.elapsed().as_secs_f64() * 1000. / ms).min(1.);
            if mode == 0 || !animations || progress == 1. {
                timeline.tween.set(None);
                target
            } else {
                start + (target - start) * (1. - (1. - progress).powi(3))
            }
        } else {
            target
        };
        if (timeline.fraction.replace(next) - next).abs() > f64::EPSILON {
            timeline.canvas.queue_draw();
        }
        if (self.seek.adjustment().upper() - duration.max(1.)).abs() >= 0.01 {
            self.seek.set_range(0., duration.max(1.));
        }
        if (self.seek.value() - position).abs() >= 0.1 {
            self.seek.set_value(position);
        }
        let clock = (position as u64, duration as u64);
        let previous = timeline.label_seconds.replace(clock);
        if clock.0 != previous.0 {
            self.position.set_text(&time_text(position));
        }
        if clock.1 != previous.1 {
            self.duration.set_text(&time_text(duration));
        }
        self.seek
            .set_sensitive(!idle && self.source_request.position().is_none() && duration > 0.);
        timeline.tween.get().is_some() || playing || wave_animating || home_animating
    }

    pub(super) fn show_timeline(self: &Rc<Self>) {
        if !self.render_timeline() || self.timeline.running.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        self.timeline.canvas.add_tick_callback(move |canvas, _| {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if canvas.is_mapped() && ui.render_timeline() {
                glib::ControlFlow::Continue
            } else {
                ui.timeline.running.set(false);
                glib::ControlFlow::Break
            }
        });
    }
}

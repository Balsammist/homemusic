use super::{details, *};
use gtk::subclass::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

mod visual {
    use super::*;

    #[derive(Default)]
    pub struct LyricVisual(pub Cell<f64>);

    #[glib::object_subclass]
    impl ObjectSubclass for LyricVisual {
        const NAME: &'static str = "HomeMusicLyricVisual";
        type Type = super::LyricVisual;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for LyricVisual {}
    impl BoxImpl for LyricVisual {}
    impl WidgetImpl for LyricVisual {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let blur = self.0.get();
            if blur > 0. {
                snapshot.push_blur(blur);
                self.parent_snapshot(snapshot);
                snapshot.pop();
            } else {
                self.parent_snapshot(snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct LyricVisual(ObjectSubclass<visual::LyricVisual>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl LyricVisual {
    pub(super) fn new() -> Self {
        glib::Object::builder()
            .property("orientation", gtk::Orientation::Vertical)
            .property("spacing", 2)
            .build()
    }

    pub(super) fn set_blur(&self, radius: f64) {
        if self.imp().0.replace(radius) != radius {
            self.queue_draw();
        }
    }
}

pub(super) struct NowLyrics {
    button: gtk::Button,
    stack: gtk::Stack,
    labels: [gtk::Label; 2],
    waveform: gtk::DrawingArea,
    wave_phase: Rc<Cell<f64>>,
    wave_running: Rc<Cell<bool>>,
    enabled: Cell<bool>,
    generation: Arc<AtomicU64>,
    prefetch: RefCell<Option<(String, Arc<details::LyricPrefetch>)>>,
    lines: RefCell<Vec<details::LyricLine>>,
    visible_line: Cell<Option<usize>>,
    active_label: Cell<usize>,
    has_line: Cell<bool>,
    display_state: Cell<DisplayState>,
    glyph_ends: RefCell<Vec<usize>>,
    paint: Cell<Option<(usize, u8)>>,
    offset: Cell<f64>,
    playing: Rc<Cell<bool>>,
    in_gap: Rc<Cell<bool>>,
    appearance: Cell<settings::LyricsAppearance>,
    animated_transition: Cell<bool>,
    motion_allowed: Rc<Cell<bool>>,
}

impl NowLyrics {
    pub(super) fn new() -> Self {
        let button = gtk::Button::new();
        button.add_css_class("now-lyric-preview");
        button.set_widget_name("now-lyric-preview");
        button.update_property(&[gtk::accessible::Property::Label(
            "Открыть полный текст песни",
        )]);
        button.set_tooltip_text(Some("Открыть полный текст песни"));
        let labels = [0, 1].map(|_| {
            let label = label("", "now-lyric-line");
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_lines(3);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label
        });
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::None);
        stack.set_transition_duration(0);
        stack.add_named(&labels[0], Some("line-a"));
        stack.add_named(&labels[1], Some("line-b"));
        let waveform = gtk::DrawingArea::new();
        waveform.set_content_height(38);
        waveform.set_content_width(96);
        waveform.set_halign(gtk::Align::Center);
        let wave_phase = Rc::new(Cell::new(0.));
        let draw_phase = wave_phase.clone();
        waveform.add_css_class("now-lyric-wave");
        waveform.set_draw_func(move |widget, cr, width, height| {
            let phase = draw_phase.get();
            let mid = f64::from(height) / 2.;
            let gap = 5.;
            let bar_width = 4.;
            let count = 7;
            let total = f64::from(count) * bar_width + f64::from(count - 1) * gap;
            let left = (f64::from(width) - total) / 2.;
            let color = widget.color();
            cr.set_source_rgba(
                color.red().into(),
                color.green().into(),
                color.blue().into(),
                0.90,
            );
            for index in 0..count {
                let wave = ((phase + f64::from(index) * 0.78).sin() + 1.) / 2.;
                let bar_height = 5. + wave * (mid - 4.).max(0.);
                let x = left + f64::from(index) * (bar_width + gap);
                cr.rectangle(x, mid - bar_height, bar_width, bar_height * 2.);
                let _ = cr.fill();
            }
        });
        stack.add_named(&waveform, Some("waveform"));
        button.set_child(Some(&stack));
        button.set_visible(false);
        let playing = Rc::new(Cell::new(false));
        let in_gap = Rc::new(Cell::new(false));
        let appearance = settings::LyricsAppearance::current();
        let motion_allowed = Rc::new(Cell::new(button.settings().is_gtk_enable_animations()));
        Self {
            button,
            stack,
            labels,
            waveform,
            wave_phase,
            wave_running: Rc::new(Cell::new(false)),
            enabled: Cell::new(false),
            generation: Arc::new(AtomicU64::new(0)),
            prefetch: RefCell::default(),
            lines: RefCell::default(),
            visible_line: Cell::new(None),
            active_label: Cell::new(0),
            has_line: Cell::new(false),
            display_state: Cell::new(DisplayState::Unknown),
            glyph_ends: RefCell::default(),
            paint: Cell::new(None),
            offset: Cell::new(0.),
            playing,
            in_gap,
            appearance: Cell::new(appearance),
            animated_transition: Cell::new(false),
            motion_allowed,
        }
    }

    pub(super) fn widget(&self) -> &gtk::Button {
        &self.button
    }

    pub(super) fn configure(&self, ui: &Ui, settings: &Value) {
        self.appearance.set(settings::LyricsAppearance::current());
        self.update_motion_policy();
        self.offset.set(
            settings["lyrics_offset"]
                .as_f64()
                .unwrap_or(0.)
                .clamp(-30., 30.),
        );
        let enabled = settings["lyrics_live_in_player"].as_bool().unwrap_or(false);
        if enabled != self.enabled.replace(enabled) {
            self.load(ui, ui.current.borrow().as_ref());
        }
    }

    pub(super) fn prefetch(&self, track: &Track) -> Option<Arc<details::LyricPrefetch>> {
        self.prefetch
            .borrow()
            .as_ref()
            .filter(|(reference, _)| *reference == track.reference)
            .map(|(_, prefetch)| prefetch.clone())
    }

    pub(super) fn load(&self, ui: &Ui, track: Option<&Track>) {
        self.prefetch.borrow_mut().take();
        self.lines.borrow_mut().clear();
        self.visible_line.set(None);
        self.has_line.set(false);
        self.display_state.set(DisplayState::Unknown);
        self.in_gap.set(false);
        self.button.set_visible(false);
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if self.enabled.get()
            && let Some(track) = track.cloned()
        {
            let tx = ui.tx.clone();
            let latest = self.generation.clone();
            let prefetch = Arc::new(details::LyricPrefetch::new());
            self.prefetch
                .replace(Some((track.reference.clone(), prefetch.clone())));
            let job = move || {
                if latest.load(Ordering::Relaxed) != generation {
                    return;
                }
                let result = prefetch
                    .get_or_init(|| details::fetch_lyrics(&details::external_agent(), &track));
                let lines = match result {
                    Ok(found) => match &found.lyrics {
                        details::Lyrics::Synced(lines) => {
                            details::sanitize_synced_metadata(lines.clone(), &track)
                        }
                        _ => Vec::new(),
                    },
                    Err(_) => Vec::new(),
                };
                let _ = tx.send_blocking(Event::NowLyrics(generation, lines));
            };
            ui.net.run(job);
        }
    }

    pub(super) fn loaded(&self, generation: u64, lines: Vec<details::LyricLine>, position: f64) {
        if self.generation.load(Ordering::Relaxed) == generation {
            *self.lines.borrow_mut() = lines;
            self.update(position);
        }
    }

    /// Playback state gates the instrumental-gap animation. Call alongside timeline updates.
    pub(super) fn set_playing(&self, playing: bool) {
        self.playing.set(playing);
        self.start_wave_if_needed();
    }

    fn start_wave_if_needed(&self) {
        if !self.playing.get()
            || !self.in_gap.get()
            || !self.motion_allowed.get()
            || !self.waveform.is_mapped()
            || self.wave_running.replace(true)
        {
            return;
        }
        let playing = self.playing.clone();
        let gap = self.in_gap.clone();
        let motion = self.motion_allowed.clone();
        let phase = self.wave_phase.clone();
        let running = self.wave_running.clone();
        let last = Cell::new(None);
        self.waveform.add_tick_callback(move |widget, clock| {
            if !playing.get()
                || !gap.get()
                || !motion.get()
                || !widget.settings().is_gtk_enable_animations()
                || !widget.is_mapped()
            {
                running.set(false);
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            if let Some(previous) = last.replace(Some(now)) {
                phase.set(
                    (phase.get() + (now - previous) as f64 / 300_000.)
                        .rem_euclid(std::f64::consts::TAU),
                );
            }
            widget.queue_draw();
            glib::ControlFlow::Continue
        });
    }

    pub(super) fn probe(&self) -> NowLyricsProbe {
        let animation_running = self.in_gap.get()
            && self.playing.get()
            && self.motion_allowed.get()
            && self.waveform.is_mapped();
        NowLyricsProbe {
            state: match self.display_state.get() {
                DisplayState::Unknown => "unknown",
                DisplayState::Line => "line",
                DisplayState::Gap => "gap",
            },
            label: if self.display_state.get() == DisplayState::Line {
                self.labels[self.active_label.get()].text().to_string()
            } else {
                String::new()
            },
            animation_running,
        }
    }

    pub(super) fn update(&self, position: f64) {
        self.update_motion_policy();
        let lines = self.lines.borrow();
        let position = position + self.offset.get();
        let Some(state) = preview_state(&lines, position) else {
            self.visible_line.set(None);
            self.in_gap.set(false);
            self.display_state.set(DisplayState::Unknown);
            self.button.set_visible(false);
            return;
        };
        let PreviewState::Line(i) = state else {
            self.visible_line.set(None);
            self.in_gap.set(true);
            self.display_state.set(DisplayState::Gap);
            self.waveform.set_visible(true);
            self.stack.set_visible_child_name("waveform");
            self.button.set_visible(true);
            return;
        };
        self.in_gap.set(false);
        self.display_state.set(DisplayState::Line);
        let line = &lines[i];
        if self.visible_line.replace(Some(i)) != Some(i) {
            let initial = !self.has_line.replace(true);
            let next_label = if initial {
                self.active_label.get()
            } else {
                1 - self.active_label.get()
            };
            let label = &self.labels[next_label];
            label.set_text(&line.words);
            label.set_halign(gtk::Align::Start);
            self.glyph_ends.replace(line.glyph_ends());
            self.paint.set(None);
            let name = if next_label == 0 { "line-a" } else { "line-b" };
            if initial {
                self.stack
                    .set_transition_type(gtk::StackTransitionType::None);
                self.stack.set_transition_duration(0);
                self.stack.set_visible_child_name(name);
                self.animated_transition.set(false);
                self.update_motion_policy();
            } else {
                self.stack.set_visible_child_name(name);
            }
            self.active_label.set(next_label);
            self.button.set_visible(true);
        }
        self.waveform.set_visible(false);
        let label = &self.labels[self.active_label.get()];
        let ends = self.glyph_ends.borrow();
        let next = lines.get(i + 1).map(|line| line.seconds);
        let appearance = self.appearance.get();
        let animation = appearance.word_animation(!line.timing.is_empty());
        let smooth = animation == 2 && self.button.settings().is_gtk_enable_animations();
        let (count, step) = if animation == 0 {
            (line.glyph_ends().len(), 0)
        } else {
            line.progress(&ends, position, next, smooth)
        };
        if self.paint.replace(Some((count, step))) != Some((count, step)) {
            details::paint_highlight(label, &ends, count, f64::from(step) / 16.);
        }
    }

    fn update_motion_policy(&self) {
        let animated = self.button.settings().is_gtk_enable_animations();
        self.motion_allowed.set(animated);
        if self.animated_transition.replace(animated) != animated {
            self.stack.set_transition_type(if animated {
                gtk::StackTransitionType::SlideUp
            } else {
                gtk::StackTransitionType::None
            });
            self.stack
                .set_transition_duration(if animated { 150 } else { 0 });
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayState {
    Unknown,
    Line,
    Gap,
}

pub(super) struct NowLyricsProbe {
    pub(super) state: &'static str,
    pub(super) label: String,
    pub(super) animation_running: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewState {
    Line(usize),
    Instrumental,
}

fn preview_state(lines: &[details::LyricLine], position: f64) -> Option<PreviewState> {
    let split = lines.partition_point(|line| line.seconds <= position);
    let has_words = |line: &details::LyricLine| !line.words.trim().is_empty();
    let current = split.checked_sub(1);
    if current.is_none()
        && position >= 0.
        && lines
            .first()
            .is_some_and(|line| line.seconds.is_finite() && line.seconds > position)
    {
        return Some(PreviewState::Instrumental);
    }
    if let Some(i) = current
        && is_instrumental_marker(&lines[i])
    {
        return Some(PreviewState::Instrumental);
    }
    if let Some(i) = current
        && has_words(&lines[i])
        && lines[i].end.is_some_and(|end| {
            end.is_finite()
                && end >= lines[i].seconds
                && position >= end
                && lines.get(i + 1).is_none_or(|next| {
                    next.seconds.is_finite() && next.seconds > end && position < next.seconds
                })
        })
    {
        return Some(PreviewState::Instrumental);
    }
    if let Some(i) = current
        && !has_words(&lines[i])
        && lines[i].seconds.is_finite()
        && lines.get(i + 1).is_some_and(has_words)
    {
        // An explicit timestamped empty lyric row marks a known gap. Ordinary missing
        // timing remains continuous and holds the last known lyric below.
        return Some(PreviewState::Instrumental);
    }
    lines[..split]
        .iter()
        .rposition(has_words)
        .map(PreviewState::Line)
        .or_else(|| {
            lines[split..]
                .iter()
                .position(has_words)
                .map(|i| PreviewState::Line(split + i))
        })
}

fn is_instrumental_marker(line: &details::LyricLine) -> bool {
    let marker = line.words.trim().to_lowercase();
    matches!(
        marker.as_str(),
        "[instrumental]" | "(instrumental)" | "♪" | "♫"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_playing_lyric_preview_holds_the_last_nonempty_line_in_gaps() {
        let lines = details::parse_lrc("[00:01]\n[00:05]<00:05>First<00:06>\n[00:09]\n[00:12]Next");
        assert_eq!(preview_state(&lines, 0.), Some(PreviewState::Instrumental));
        assert_eq!(preview_state(&lines, 8.), Some(PreviewState::Instrumental));
        assert_eq!(preview_state(&lines, 10.), Some(PreviewState::Instrumental));
        assert_eq!(preview_state(&lines, 12.), Some(PreviewState::Line(3)));
        assert_eq!(preview_state(&lines, 20.), Some(PreviewState::Line(3)));
        assert_eq!(preview_state(&lines[..1], 20.), None);
    }

    #[test]
    fn unknown_timing_holds_last_lyric_and_markers_define_gaps() {
        let untimed = details::parse_lrc("[00:01]First\n[00:09]Next");
        assert_eq!(preview_state(&untimed, 5.), Some(PreviewState::Line(0)));
        let marker = details::parse_lrc("[00:01]First\n[00:05][Instrumental]\n[00:09]Next");
        assert_eq!(preview_state(&marker, 7.), Some(PreviewState::Instrumental));
    }

    #[test]
    fn a_trustworthy_line_end_exposes_only_the_interval_before_the_next_line() {
        let lines = vec![
            details::LyricLine {
                seconds: 1.,
                words: "First".into(),
                end: Some(3.),
                ..Default::default()
            },
            details::LyricLine {
                seconds: 5.,
                words: "Next".into(),
                ..Default::default()
            },
        ];
        assert_eq!(preview_state(&lines, 2.), Some(PreviewState::Line(0)));
        assert_eq!(preview_state(&lines, 3.), Some(PreviewState::Instrumental));
        assert_eq!(preview_state(&lines, 4.9), Some(PreviewState::Instrumental));
        assert_eq!(preview_state(&lines, 5.), Some(PreviewState::Line(1)));
    }
}

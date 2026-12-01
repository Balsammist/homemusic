use super::{details, *};
use gtk::subclass::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

mod column {
    use super::*;

    #[derive(Default)]
    pub struct Column(pub RefCell<Option<gtk::Widget>>);

    #[glib::object_subclass]
    impl ObjectSubclass for Column {
        const NAME: &'static str = "HomeMusicLyricsColumn";
        type Type = super::LyricsColumn;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Column {
        fn dispose(&self) {
            if let Some(child) = self.0.borrow_mut().take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Column {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let child = self.0.borrow();
            let Some(child) = child.as_ref() else { return (0, 0, -1, -1) };
            if orientation == gtk::Orientation::Horizontal {
                let (minimum, natural, _, _) = child.measure(orientation, for_size);
                (minimum.min(780), natural.min(780), -1, -1)
            } else {
                child.measure(orientation, for_size.min(780))
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(child) = self.0.borrow().as_ref() {
                let column = width.min(780);
                let offset = gtk::graphene::Point::new((width - column) as f32 * 0.5, 0.);
                child.allocate(column, height, baseline, Some(gtk::gsk::Transform::new().translate(&offset)));
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(child) = self.0.borrow().as_ref() {
                self.obj().snapshot_child(child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct LyricsColumn(ObjectSubclass<column::Column>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LyricsColumn {
    pub(super) fn new(content: &impl IsA<gtk::Widget>) -> Self {
        let column: Self = glib::Object::new();
        content.set_parent(&column);
        column.imp().0.replace(Some(content.as_ref().clone()));
        column
    }
}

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
    wave_levels: Rc<Cell<[f64; 7]>>,
    wave_targets: Rc<Cell<[f64; 7]>>,
    duration: Cell<f64>,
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
        stack.set_vhomogeneous(false);
        stack.set_interpolate_size(true);
        stack.set_overflow(gtk::Overflow::Hidden);
        button.set_overflow(gtk::Overflow::Hidden);
        stack.set_transition_type(gtk::StackTransitionType::None);
        stack.set_transition_duration(0);
        stack.add_named(&labels[0], Some("line-a"));
        stack.add_named(&labels[1], Some("line-b"));
        let waveform = gtk::DrawingArea::new();
        waveform.set_content_height(20);
        waveform.set_content_width(96);
        waveform.set_halign(gtk::Align::Center);
        waveform.set_valign(gtk::Align::Center);
        let wave_levels = Rc::new(Cell::new([0.; 7]));
        let draw_levels = wave_levels.clone();
        waveform.add_css_class("now-lyric-wave");
        waveform.set_draw_func(move |widget, cr, width, height| {
            let levels = draw_levels.get();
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
            for (index, level) in levels.into_iter().enumerate() {
                let bar_height = 1.5 + level * (mid - 1.5).max(0.);
                let x = left + index as f64 * (bar_width + gap) + bar_width / 2.;
                cr.set_line_width(bar_width);
                cr.set_line_cap(gtk::cairo::LineCap::Round);
                cr.move_to(x, mid - bar_height + 1.);
                cr.line_to(x, mid + bar_height - 1.);
                let _ = cr.stroke();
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
            wave_levels,
            wave_targets: Rc::new(Cell::new([0.; 7])),
            duration: Cell::new(0.),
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
        let levels = self.wave_levels.clone();
        let targets = self.wave_targets.clone();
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
                let delta = (now - previous) as f64 / 1_000_000.;
                let old = levels.get();
                let desired = targets.get();
                levels.set(std::array::from_fn(|i| {
                    let time = if desired[i] > old[i] { 0.045 } else { 0.14 };
                    old[i] + (desired[i] - old[i]) * (1. - (-delta / time).exp())
                }));
            }
            widget.queue_draw();
            glib::ControlFlow::Continue
        });
    }

    pub(super) fn visualizing(&self) -> bool {
        self.in_gap.get()
            && self.playing.get()
            && self.motion_allowed.get()
            && self.waveform.is_mapped()
    }

    pub(super) fn set_spectrum(&self, levels: [f64; 7], duration: f64) {
        self.wave_targets.set(levels);
        self.duration.set(duration);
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
        let Some(state) = preview_state(&lines, position, self.duration.get()) else {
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
                .set_transition_duration(if animated { 240 } else { 0 });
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

fn preview_state(
    lines: &[details::LyricLine],
    position: f64,
    duration: f64,
) -> Option<PreviewState> {
    let spoken =
        |line: &details::LyricLine| !line.words.trim().is_empty() && !is_instrumental_marker(line);
    let split = lines.partition_point(|line| line.seconds <= position);
    let next = lines[split..].iter().position(spoken).map(|i| split + i);
    let previous = lines[..split].iter().rposition(spoken);
    let Some(index) = previous else {
        return if position >= 0.
            && (next.is_some() || lines[..split].iter().any(is_instrumental_marker))
        {
            Some(PreviewState::Instrumental)
        } else {
            next.map(PreviewState::Line)
        };
    };
    let line = &lines[index];
    let later = next.map(|i| lines[i].seconds).unwrap_or(duration);
    let marker = lines[index + 1..split]
        .iter()
        .find(|line| is_instrumental_marker(line) || line.words.trim().is_empty())
        .map(|line| line.seconds);
    let end = match (
        line.end
            .filter(|end| end.is_finite() && *end > line.seconds),
        marker,
    ) {
        (Some(end), Some(marker)) => Some(end.max(marker)),
        (Some(end), None) => Some(end),
        (None, Some(marker)) => Some(marker),
        _ => None,
    };
    if end.is_some_and(|end| later.is_finite() && later - end >= 8. && position >= end + 2.) {
        Some(PreviewState::Instrumental)
    } else {
        Some(PreviewState::Line(index))
    }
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
    fn only_long_confirmed_gaps_show_a_visualizer_after_the_hold() {
        let lines = details::parse_lrc("[00:01]<00:01>First<00:03>\n[00:13]Next");
        assert_eq!(
            preview_state(&lines, 0., 20.),
            Some(PreviewState::Instrumental)
        );
        assert_eq!(preview_state(&lines, 4.9, 20.), Some(PreviewState::Line(0)));
        assert_eq!(
            preview_state(&lines, 5., 20.),
            Some(PreviewState::Instrumental)
        );
        assert_eq!(preview_state(&lines, 13., 20.), Some(PreviewState::Line(1)));
        let short = details::parse_lrc("[00:01]<00:01>First<00:03>\n[00:09]Next");
        assert_eq!(preview_state(&short, 6., 20.), Some(PreviewState::Line(0)));
        let untimed = details::parse_lrc("[00:01]First\n[00:20]Next");
        assert_eq!(
            preview_state(&untimed, 12., 40.),
            Some(PreviewState::Line(0))
        );
    }
}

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
    pub struct LyricVisual {
        pub blur: Cell<f64>,
        pub shift: Cell<f32>,
    }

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
            let shift = self.shift.get();
            if shift != 0. {
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(0., shift));
            }
            let blur = self.blur.get();
            if blur > 0. {
                snapshot.push_blur(blur);
                self.parent_snapshot(snapshot);
                snapshot.pop();
            } else {
                self.parent_snapshot(snapshot);
            }
            if shift != 0. {
                snapshot.restore();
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
        if self.imp().blur.replace(radius) != radius {
            self.queue_draw();
        }
    }

    pub(super) fn blur(&self) -> f64 {
        self.imp().blur.get()
    }

    pub(super) fn set_shift(&self, shift: f32, animate: bool) {
        let current = self.imp().shift.get();
        let next = if animate && (current - shift).abs() > 0.06 {
            current + (shift - current) * 0.32
        } else {
            shift
        };
        if self.imp().shift.replace(next) != next {
            self.queue_draw();
        }
    }
}

mod ink {
    use super::*;
    use super::settings::LyricsStyle;
    use gtk::{graphene, gsk, pango};

    #[derive(Default)]
    pub struct Ink {
        pub label: glib::WeakRef<gtk::Label>,
        pub(super) paint: Cell<Option<details::LyricPaint>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Ink {
        const NAME: &'static str = "HomeMusicLyricInk";
        type Type = super::LyricInk;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Ink {}
    impl BoxImpl for Ink {}

    #[derive(Clone, Copy, PartialEq, Debug)]
    struct Effect {
        alpha: f32,
        glow: f32,
        lift: f32,
        sweep: Option<f32>,
    }

    fn effect(paint: details::LyricPaint, glyph: usize, height: f32) -> Effect {
        let progress = ((paint.count as f32 + f32::from(paint.step) / 16.) - glyph as f32)
            .clamp(0., 1.);
        let mut result = Effect {
            alpha: 0.45 + 0.55 * progress,
            glow: 0.,
            lift: 0.,
            sweep: None,
        };
        if matches!(paint.style, LyricsStyle::Simple | LyricsStyle::Braccato | LyricsStyle::Expressive)
            && progress > 0. && progress < 1.
        {
            result.sweep = Some(progress);
            result.alpha = 1.;
        }
        let Some(accent) = paint.emphasis else { return result };
        if paint.style == LyricsStyle::Apple && glyph < accent.first {
            result.lift = height * 0.055;
        }
        if !(accent.first..accent.last).contains(&glyph) { return result; }
        let phase = f32::from(accent.phase) / 120.;
        let envelope = (std::f32::consts::PI * phase).sin().powi(2);
        let duration = accent.duration_ms as f32;
        let elapsed = duration * phase;
        let index = (glyph - accent.first) as f32;
        match paint.style {
            LyricsStyle::Apple => {
                result.glow = 0.30 * envelope * progress;
                let rise = phase * phase * (3. - 2. * phase);
                result.lift = height * 0.055 * rise;
            }
            LyricsStyle::Braccato => {
                // Fit the complete rise and return inside the syllable, even on a seek.
                let letters = accent.last - accent.first;
                let pulse = if duration >= 1500. && letters > 1 {
                    let delay = (duration - 900.) * index / (letters - 1) as f32;
                    ((elapsed - delay) / 900.).clamp(0., 1.)
                } else {
                    (elapsed / 1000.).max(phase).min(1.)
                };
                let arc = (std::f32::consts::PI * pulse).sin().powi(2);
                let strength = arc * (duration / 350.).min(1.);
                result.lift = height * 0.065 * strength;
                result.glow = 0.48 * strength;
            }
            LyricsStyle::Expressive => {
                let fade = (elapsed.min(duration - elapsed) / 200.).clamp(0., 1.);
                let sustained = ((duration - 700.) / 500.).clamp(0., 1.);
                let wave = (elapsed * 0.006 - index * 0.65).sin() * fade * sustained;
                result.lift = height * (0.026 * envelope * (duration / 400.).min(1.) + 0.068 * wave);
                result.glow = fade * (0.22 + 0.20 * envelope + 0.10 * wave);
            }
            _ => {}
        }
        result
    }

    // Mask just the glyph under the playhead. Reverse the gradient for RTL runs.
    fn sweep_mask(snapshot: &gtk::Snapshot, clip: &graphene::Rect, fraction: f32) {
        let left = clip.x();
        let right = left + clip.width();
        let (start, end) = if fraction < 0. { (right, left) } else { (left, right) };
        let center = fraction.abs() * 1.5 - 0.25;
        let stop = |offset: f32| {
            let lit = ((center - offset) * 2. + 0.5).clamp(0., 1.);
            gsk::ColorStop::new(offset, gdk::RGBA::new(1., 1., 1., 0.45 + 0.55 * lit))
        };
        snapshot.push_mask(gsk::MaskMode::Alpha);
        snapshot.append_linear_gradient(
            clip, &graphene::Point::new(start, clip.y()), &graphene::Point::new(end, clip.y()),
            &[stop(0.), stop((center - 0.25).max(0.)), stop((center + 0.25).min(1.)), stop(1.)],
        );
        snapshot.pop();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn simple_sweeps_only_the_partial_glyph_without_motion() {
            let line = &details::parse_lrc("[00:00]АБВГ")[0];
            let ends = line.glyph_ends();
            let paint = line.paint(&ends, 1.5, Some(4.), LyricsStyle::Simple, true);
            for glyph in 0..4 {
                let fx = effect(paint, glyph, 40.);
                assert_eq!(fx.sweep, (glyph == 1).then_some(0.5));
                assert_eq!((fx.glow, fx.lift), (0., 0.));
            }
            assert_eq!(effect(paint, 0, 40.).alpha, 1.);
            assert_eq!(effect(paint, 2, 40.).alpha, 0.45);
        }

        #[test]
        fn sustained_syllable_moves_locally_and_seeking_restores_the_same_frame() {
            let line = &details::parse_lrc("[00:00]<00:00.00>Да <00:00.40>море<00:02.40>!")[0];
            let ends = line.glyph_ends();
            for style in [LyricsStyle::Braccato, LyricsStyle::Expressive] {
                let frame = |t| line.paint(&ends, t, Some(3.), style, true);
                let paint = frame(0.85);
                assert_eq!(paint.emphasis.unwrap().duration_ms, 2000);
                assert_eq!(effect(paint, 0, 40.).lift, 0.);
                assert_ne!(effect(paint, 3, 40.).lift, effect(paint, 6, 40.).lift);
                for ms in 0..3000 {
                    let paint = frame(f64::from(ms) / 1000.);
                    for glyph in 0..ends.len() {
                        let fx = effect(paint, glyph, 40.);
                        assert!(fx.lift.abs() < 4.);
                        assert!((0.45..=1.).contains(&fx.alpha));
                        assert!((0.0..=1.).contains(&fx.glow));
                    }
                }
                assert!(paint == frame(0.85));
                let stopped = line.paint(&ends, 0.85, Some(3.), style, false);
                assert!(stopped.emphasis.is_none());
                assert_eq!(stopped.step, 0);
            }
        }

        #[test]
        fn expressive_groups_hyphenated_syllables_but_keeps_the_timed_sweep() {
            let line = &details::parse_lrc(
                "[00:00]<00:00.00>ко-<00:00.30>ле‑<00:00.80>со<00:01.50> рядом<00:02.00>"
            )[0];
            let ends = line.glyph_ends();
            for t in [0.1, 0.299, 0.301, 0.7, 0.85, 1.4] {
                let frame = line.paint(&ends, t, None, LyricsStyle::Expressive, true);
                let plain = line.paint(&ends, t, None, LyricsStyle::Simple, true);
                assert_eq!((frame.count, frame.step), (plain.count, plain.step));
                let group = frame.emphasis.unwrap();
                assert_eq!((group.first, group.last, group.duration_ms), (0, 8, 1500));
                assert_eq!(group.phase, (t * 80.).round() as u8);
            }
            let other = line.paint(&ends, 0.4, None, LyricsStyle::Braccato, true);
            assert_eq!(other.emphasis.unwrap().duration_ms, 500);
            let clipped = line.paint(&ends, 0.4, Some(0.9), LyricsStyle::Expressive, true);
            assert_eq!(clipped.emphasis.unwrap().duration_ms, 900);
            let next = line.paint(&ends, 1.55, None, LyricsStyle::Expressive, true);
            assert_eq!(next.emphasis.unwrap().first, 8);
        }

        #[test]
        fn expressive_does_not_join_unmarked_words_or_dash_separated_phrases() {
            for (left, right) in [("一", "二"), ("слово-", " новое"), ("да —", "нет"), ("A", "B")] {
                let line = &details::parse_lrc(&format!(
                    "[00:00]<00:00.00>{left}<00:00.30>{right}<00:01.00>"
                ))[0];
                let frame = line.paint(&line.glyph_ends(), 0.1, None, LyricsStyle::Expressive, true);
                assert_eq!(frame.emphasis.unwrap().duration_ms, 300);
            }
        }

        #[test]
        fn motion_stops_at_the_same_boundary_as_the_sweep() {
            let line = &details::parse_lrc("[00:00]<00:00.00>One <00:00.40>two")[0];
            let ends = line.glyph_ends();
            for (deadline, duration) in [(10., 400), (0.65, 250)] {
                let paint = line.paint(&ends, 0.85, Some(deadline), LyricsStyle::Expressive, true);
                let accent = paint.emphasis.unwrap();
                assert_eq!((accent.duration_ms, accent.phase), (duration, 120));
                assert_eq!(paint.count, ends.len());
                assert!(effect(paint, 5, 40.).lift.abs() < 0.001);
            }
        }
    }

    impl WidgetImpl for Ink {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (Some(paint), Some(label)) = (self.paint.get(), self.label.upgrade()) else {
                self.parent_snapshot(snapshot);
                return;
            };
            let layout = label.layout();
            let Some(bounds) = label.compute_bounds(&*self.obj()) else {
                self.parent_snapshot(snapshot);
                return;
            };
            let (x, y) = label.layout_offsets();
            let x = bounds.x() + x as f32;
            let y = bounds.y() + y as f32;
            let color = label.color();
            let source = gtk::Snapshot::new();
            source.translate(&graphene::Point::new(x, y));
            source.append_layout(&layout, &color);
            let Some(node) = source.to_node() else { return };
            let unit = pango::SCALE as f32;
            let mut runs: Vec<(graphene::Rect, Effect)> = Vec::new();
            for (glyph, (byte, _)) in label.text().char_indices().enumerate() {
                let rect = layout.index_to_pos(byte as i32);
                if rect.width() == 0 { continue; }
                let left = x + rect.x().min(rect.x() + rect.width()) as f32 / unit;
                let top = y + rect.y() as f32 / unit;
                let width = rect.width().unsigned_abs() as f32 / unit;
                let height = rect.height() as f32 / unit;
                let mut effect = effect(paint, glyph, height);
                if rect.width() < 0 {
                    effect.sweep = effect.sweep.map(|progress| -progress);
                }
                let part = graphene::Rect::new(left, top - 2., width, height + 4.);
                if let Some((previous, previous_effect)) = runs.last_mut()
                    && *previous_effect == effect && (previous.y() - part.y()).abs() < 0.1
                    && ((previous.x() + previous.width() - part.x()).abs() < 0.15
                        || (part.x() + part.width() - previous.x()).abs() < 0.15)
                {
                    *previous = previous.union(&part);
                } else {
                    runs.push((part, effect));
                }
            }
            for (clip, effect) in runs {
                if effect.lift != 0. {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(0., -effect.lift));
                }
                snapshot.push_opacity(f64::from(effect.alpha));
                if effect.glow > 0.015 {
                    let glow = gdk::RGBA::new(color.red(), color.green(), color.blue(), effect.glow);
                    snapshot.push_shadow(&[gsk::Shadow::new(glow, 0., 0., 5.)]);
                }
                if let Some(fraction) = effect.sweep {
                    sweep_mask(snapshot, &clip, fraction);
                } else {
                    snapshot.push_clip(&clip);
                }
                snapshot.append_node(&node);
                snapshot.pop();
                if effect.glow > 0.015 {
                    snapshot.pop();
                }
                snapshot.pop();
                if effect.lift != 0. {
                    snapshot.restore();
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct LyricInk(ObjectSubclass<ink::Ink>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl LyricInk {
    pub(super) fn new(label: &gtk::Label) -> Self {
        let ink: Self = glib::Object::new();
        ink.set_orientation(gtk::Orientation::Vertical);
        ink.append(label);
        ink.imp().label.set(Some(label));
        ink
    }

    pub(super) fn label(&self) -> Option<gtk::Label> {
        self.imp().label.upgrade()
    }

    pub(super) fn sync_wrapping(label: &gtk::Label) {
        if label.width() <= 0 {
            return;
        }
        let wrapped = label.layout().line_count() > 1;
        if wrapped && !label.has_css_class("lyrics-wrapped") {
            label.add_css_class("lyrics-wrapped");
        } else if !wrapped && label.has_css_class("lyrics-wrapped") {
            label.remove_css_class("lyrics-wrapped");
        }
    }

    pub(super) fn paint(&self, paint: Option<details::LyricPaint>, glyphs: &[usize], motion: bool) {
        let Some(label) = self.label() else { return };
        let composite = paint.filter(|paint| {
            motion && paint.style != settings::LyricsStyle::None
        });
        if composite.is_some() {
            if label.attributes().is_some() {
                label.set_attributes(None);
            }
        } else if let Some(paint) = paint {
            details::paint_highlight(&label, glyphs, paint.count, f64::from(paint.step) / 16.);
        } else if label.attributes().is_some() {
            label.set_attributes(None);
        }
        if self.imp().paint.replace(composite) != composite {
            self.queue_draw();
        }
    }
}

pub(super) const LYRICS_ANCHOR: f64 = 0.44;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CameraMotion {
    Standard,
    Expressive,
    Instant,
}

impl CameraMotion {
    pub(super) fn from_choice(index: u64) -> Self {
        match index {
            0 => Self::Standard,
            2 => Self::Instant,
            _ => Self::Expressive,
        }
    }
}

#[derive(Default)]
pub(super) struct LyricCamera {
    velocity: f64,
    frame: Option<i64>,
    position: Option<f64>,
}

impl LyricCamera {
    pub(super) fn follow(
        &mut self, value: f64, target: Option<f64>, frame: i64, motion: CameraMotion, cue_spacing: f64,
    ) -> f64 {
        let Some(target) = target else {
            *self = Self::default();
            return value;
        };
        let previous = self.frame.replace(frame);
        let position = self.position.filter(|old| (old - value).abs() < 1.).unwrap_or(value);
        let time = previous.map_or(0., |time| ((frame - time) as f64 / 1_000_000.).clamp(0., 0.05));
        if motion == CameraMotion::Instant {
            self.velocity = 0.;
            self.position = Some(target);
            return target;
        }
        let frequency = if motion == CameraMotion::Expressive {
            10.5 + (0.9 - cue_spacing.clamp(0.15, 0.9)) * 12.
        } else {
            14.
        };
        let error = position - target;
        let slope = self.velocity + frequency * error;
        let decay = (-frequency * time).exp();
        let mut next = target + (error + slope * time) * decay;
        self.velocity = (self.velocity - frequency * slope * time) * decay;
        if (next - target).abs() < 0.08 && self.velocity.abs() < 2. {
            next = target;
            self.velocity = 0.;
        }
        self.position = Some(next);
        next
    }
}

#[derive(Default)]
pub(super) struct LyricClock(Option<(i64, f64)>);

impl LyricClock {
    pub(super) fn position(&mut self, raw: f64, frame: i64, playing: bool) -> f64 {
        let position = match self.0.filter(|(_, last)| playing && raw.is_finite() && last.is_finite()) {
            Some((time, last)) if (raw - last).abs() < 0.12 => {
                let elapsed = ((frame - time) as f64 / 1_000_000.).clamp(0., 0.05);
                let predicted = last + elapsed;
                let filtered = predicted + (raw - predicted) * 0.35;
                filtered.min(raw + 0.035).max(last)
            }
            _ => raw,
        };
        self.0 = Some((frame, position));
        position
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LyricGap {
    pub(super) before_line: usize,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) next_start: f64,
}

pub(super) fn lyric_gaps(lines: &[details::LyricLine]) -> Vec<LyricGap> {
    let mut gaps = Vec::new();
    let mut last_end = Some(0.);
    let mut seen_line = false;
    for (index, line) in lines.iter().enumerate() {
        if line.words.trim().is_empty() || is_instrumental_marker(line) {
            last_end = Some(last_end.unwrap_or(0_f64).max(line.seconds));
            continue;
        }
        if let Some(end) = last_end.filter(|end| line.seconds - end >= 7.) {
            gaps.push(LyricGap {
                before_line: index,
                start: if seen_line { end + 0.310 } else { end },
                end: line.seconds - 0.800,
                next_start: line.seconds,
            });
        }
        seen_line = true;
        last_end = line.timed_end().map(|end| {
            end.max(last_end.unwrap_or(0.))
                .max(line.backing.as_ref().and_then(|voice| voice.timed_end()).unwrap_or(0.))
        });
    }
    gaps
}

#[derive(Clone, Copy, Default, PartialEq)]
struct GapPaint {
    progress: f64,
    phase: f64,
    alpha: f64,
    scale: f64,
}

pub(super) struct GapIndicator {
    pub(super) widget: gtk::DrawingArea,
    pub(super) interval: LyricGap,
    paint: Rc<Cell<GapPaint>>,
    shown_at: Cell<Option<i64>>,
    closing_at: Cell<Option<i64>>,
    last_frame: Cell<i64>,
}

impl GapIndicator {
    pub(super) fn new(interval: LyricGap) -> Self {
        let widget = gtk::DrawingArea::new();
        widget.set_content_height(72);
        widget.set_visible(false);
        widget.set_can_target(false);
        widget.set_widget_name("lyrics-gap-indicator");
        widget.set_accessible_role(gtk::AccessibleRole::Presentation);
        let paint = Rc::new(Cell::new(GapPaint::default()));
        let current = paint.clone();
        widget.set_draw_func(move |widget, cr, width, _| {
            let GapPaint { progress, phase, alpha, scale } = current.get();
            if alpha <= 0. || scale <= 0. {
                return;
            }
            let color = widget.color();
            cr.translate(f64::from(width) / 2., f64::from(widget.height()) / 2.);
            cr.scale(scale, scale);
            cr.set_line_width(3.);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            let ink = |opacity| cr.set_source_rgba(
                color.red().into(), color.green().into(), color.blue().into(), opacity,
            );
            let start = -std::f64::consts::FRAC_PI_2;
            let sweep = std::f64::consts::TAU * progress;
            ink(alpha * 0.4);
            if progress < 1. {
                cr.arc(0., 0., 14.5, start + sweep, start + std::f64::consts::TAU);
                let _ = cr.stroke();
            }
            if sweep > 0. {
                ink(alpha);
                let steps = ((sweep * 20.).ceil() as usize).max(1);
                for step in 0..=steps {
                    let fraction = step as f64 / steps as f64;
                    let angle = start + sweep * fraction;
                    let taper = (fraction * 8.).min((1. - fraction) * 8.).clamp(0., 1.);
                    let radius = 14.5 + 1.6 * taper * (7. * angle - phase).sin();
                    let (y, x) = angle.sin_cos();
                    if step == 0 {
                        cr.move_to(radius * x, radius * y);
                    } else {
                        cr.line_to(radius * x, radius * y);
                    }
                }
                let _ = cr.stroke();
            }
        });
        Self { widget, interval, paint, shown_at: Cell::new(None), closing_at: Cell::new(None), last_frame: Cell::new(0) }
    }

    pub(super) fn is_painted(&self) -> bool {
        self.widget.is_visible() && self.paint.get().alpha > 0.9
    }

    pub(super) fn update(&self, position: f64, frame: i64, playing: bool, motion: bool) {
        let LyricGap { start, end, next_start, .. } = self.interval;
        let inside = (start..end).contains(&position);
        let mut paint = self.paint.get();
        let since = |at| (frame - at) as f64 / 1_000_000.;
        if inside {
            let shown = self.shown_at.get().unwrap_or_else(|| {
                if motion { frame } else { frame - 500_000 }
            });
            self.shown_at.set(Some(shown));
            self.closing_at.set(None);
            let elapsed = since(shown);
            paint.alpha = if motion { ease((elapsed - 0.300) / 0.200) } else { 1. };
            paint.scale = 1.;
            paint.progress = ((position - start) / (end - start)).clamp(0., 1.);
            let last = self.last_frame.replace(frame);
            if playing && motion && last != 0 {
                paint.phase = (paint.phase + since(last).clamp(0., 0.1) * 5.)
                    .rem_euclid(std::f64::consts::TAU);
            }
        } else {
            let was_shown = self.shown_at.take().is_some();
            self.last_frame.set(0);
            if was_shown && motion && (end..next_start + 0.5).contains(&position) && paint.alpha > 0. {
                self.closing_at.set(Some(frame));
            }
            if let Some(closing) = self.closing_at.get().filter(|_| motion && position >= end) {
                let elapsed = since(closing);
                paint.progress = 1.;
                paint.alpha = 1. - ease((elapsed - 0.500) / 0.200);
                paint.scale = if elapsed < 0.280 {
                    1. + 0.2 * ease(elapsed / 0.280)
                } else {
                    1.2 * (1. - ease((elapsed - 0.280) / 0.520))
                };
                if elapsed >= 0.850 || position >= next_start + 0.5 {
                    self.closing_at.set(None);
                }
            } else {
                self.closing_at.set(None);
            }
        }
        let visible = inside || self.closing_at.get().is_some();
        let extent = if !motion {
            1.
        } else if let Some(shown) = self.shown_at.get() {
            smooth_extent(since(shown) / 0.28)
        } else if let Some(closing) = self.closing_at.get() {
            1. - smooth_extent((since(closing) - 0.12) / 0.73)
        } else {
            0.
        };
        let height = (72. * extent).round().max(1.) as i32;
        if self.widget.content_height() != height {
            self.widget.set_content_height(height);
        }
        if self.widget.is_visible() != visible {
            self.widget.set_visible(visible);
        }
        if visible && self.paint.replace(paint) != paint {
            self.widget.queue_draw();
        }
    }
}

fn ease(t: f64) -> f64 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

fn smooth_extent(t: f64) -> f64 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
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
    settings_preview_visible: Cell<bool>,
    generation: Arc<AtomicU64>,
    lines: RefCell<Vec<details::LyricLine>>,
    document: RefCell<Option<Rc<super::lyric_sources::Match>>>,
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
            label.set_valign(gtk::Align::Start);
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
            settings_preview_visible: Cell::new(false),
            generation: Arc::new(AtomicU64::new(0)),
            lines: RefCell::default(),
            document: RefCell::default(),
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
        self.refresh_offset(ui.current.borrow().as_ref());
        let enabled = settings["lyrics_live_in_player"].as_bool().unwrap_or(false);
        if enabled != self.enabled.replace(enabled) {
            self.load(ui, ui.current.borrow().as_ref());
        }
    }


    pub(super) fn set_settings_preview_visible(&self, ui: &Ui, visible: bool) {
        if self.settings_preview_visible.replace(visible) != visible && !self.enabled.get() {
            self.load(ui, ui.current.borrow().as_ref());
        }
    }

    pub(super) fn preview_document(&self) -> Option<Rc<super::lyric_sources::Match>> {
        self.document.borrow().clone()
    }

    pub(super) fn preview_position(&self, seconds: f64) -> f64 {
        seconds + self.offset.get()
    }

    pub(super) fn load(&self, ui: &Ui, track: Option<&Track>) {
        self.refresh_offset(track);
        self.lines.borrow_mut().clear();
        self.document.borrow_mut().take();
        self.visible_line.set(None);
        self.has_line.set(false);
        self.display_state.set(DisplayState::Unknown);
        self.in_gap.set(false);
        self.button.set_visible(false);
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if (self.enabled.get() || self.settings_preview_visible.get())
            && let Some(track) = track.cloned()
        {
            let tx = ui.tx.clone();
            let latest = self.generation.clone();
            let api = ui.api.clone();
            let job = move || {
                if latest.load(Ordering::Relaxed) != generation {
                    return;
                }
                let store = metadata_disk::Store::new(&api);
                let key = metadata_disk::track_key(&track, "lyrics");
                let preferred = details::preferred_lyrics_provider(&track);
                let cached = preferred.is_none().then(|| {
                    details::custom_lyrics(&track).or_else(|| details::saved_lyrics(&track))
                        .or_else(|| store.as_ref().and_then(|store| store.read(&key)))
                }).flatten();
                let publish = move |found: &super::lyric_sources::Match, track: &Track, tx: &async_channel::Sender<Event>| {
                    let mut found = found.clone();
                    found.lyrics = details::sanitize_lyrics(found.lyrics, track);
                    let _ = tx.send_blocking(Event::NowLyrics(generation, Some(found)));
                };
                if let Some(found) = &cached {
                    publish(found, &track, &tx);
                    return;
                }
                details::reader_workers().run(move || {
                    if latest.load(Ordering::Relaxed) != generation { return; }
                    let mut published = false;
                    let result = details::fetch_lyrics_with_updates(&details::external_agent(), &track, |found| {
                        publish(found, &track, &tx);
                        published = true;
                    });
                    if let Ok(found) = result {
                        if !published { publish(&found, &track, &tx); }
                        if preferred.is_none() && found.source.is_some() && let Some(store) = store {
                            store.write(&key, &found);
                        }
                    } else if !published {
                        let _ = tx.send_blocking(Event::NowLyrics(generation, None));
                    }
                });
            };
            metadata_disk::disk().run(job);
        }
    }

    pub(super) fn refresh_offset(&self, track: Option<&Track>) {
        self.offset.set(settings::LyricsAppearance::current().offset_seconds + track.map_or(0., details::track_lyrics_offset));
    }

    pub(super) fn loaded(&self, generation: u64, found: Option<super::lyric_sources::Match>, position: f64) {
        if self.generation.load(Ordering::Relaxed) == generation {
            *self.lines.borrow_mut() = match found.as_ref().map(|found| &found.lyrics) {
                Some(details::Lyrics::Synced(lines)) => lines.clone(),
                _ => Vec::new(),
            };
            self.document.replace(found.map(Rc::new));
            self.visible_line.set(None);
            self.update(position);
        }
    }

    pub(super) fn show_selected(&self, found: Option<super::lyric_sources::Match>, position: f64) {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.loaded(generation, found, position);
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
        if !self.enabled.get() {
            return;
        }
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
        let smooth = self.button.settings().is_gtk_enable_animations();
        let (count, step) = if animation == settings::LyricsStyle::None {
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
                gtk::StackTransitionType::Crossfade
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
    fn lyrics_clock_holds_small_backward_samples_and_tracks_seeks() {
        let mut clock = LyricClock::default();
        let initial = clock.position(3.0, 0, true);
        let forward = clock.position(3.016, 16_000, true);
        let jitter = clock.position(3.008, 32_000, true);
        assert!(forward > initial && jitter >= forward);
        assert_eq!(clock.position(1.0, 48_000, true), 1.0);
        assert_eq!(clock.position(1.006, 64_000, false), 1.006);
    }

    #[test]
    fn lyrics_camera_keeps_velocity_when_the_target_moves() {
        let mut camera = LyricCamera::default();
        let mut position = 0.;
        let mut previous_step = 0.;
        for frame in 0..55 {
            let target = if frame < 5 { 95. } else { 110. };
            let next = camera.follow(position, Some(target), frame * 16_667, CameraMotion::Standard, 1.);
            let step = next - position;
            assert!((0. ..=12.).contains(&step));
            if frame == 5 {
                assert!(step > previous_step * 0.8);
            }
            position = next;
            previous_step = step;
        }
        assert!((position - 110.).abs() < 0.1);
        assert_eq!(camera.follow(position, Some(40.), 1_000_000, CameraMotion::Instant, 1.), 40.);
    }

    #[test]
    fn lyrics_gaps_use_source_ends_and_stop_before_the_next_line() {
        let mut lines = details::parse_lrc(
            "[00:08.00]<00:08.00>First<00:09.00>\n[00:17.00]<00:17.00>Second<00:20.00>\n[00:26.00]Third",
        );
        assert_eq!(lyric_gaps(&lines), [
            LyricGap { before_line: 0, start: 0., end: 7.2, next_start: 8. },
            LyricGap { before_line: 1, start: 9.31, end: 16.2, next_start: 17. },
        ]);
        lines[0].backing = Some(Box::new(details::LyricLine {
            seconds: 8.5, end: Some(11.), ..Default::default()
        }));
        assert_eq!(lyric_gaps(&lines).len(), 1);
    }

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

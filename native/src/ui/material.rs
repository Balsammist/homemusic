use super::*;

pub(super) const SEEK_INSET: f64 = 12.;
pub(super) const SLIDER_HEIGHT: i32 = 44;

pub(super) struct PanelFace {
    canvas: gtk::DrawingArea,
    angle: Rc<Cell<f64>>,
    open: Cell<bool>,
    revision: Rc<Cell<u32>>,
}

impl PanelFace {
    pub(super) fn new(button: &impl IsA<gtk::Button>, leading: bool) -> Self {
        let canvas = gtk::DrawingArea::new();
        canvas.set_content_width(24);
        canvas.set_content_height(24);
        canvas.set_can_target(false);
        canvas.add_css_class("theme-painted");
        canvas.set_accessible_role(gtk::AccessibleRole::Presentation);
        let angle = Rc::new(Cell::new(0.));
        let position = angle.clone();
        canvas.set_draw_func(move |widget, cr, width, height| {
            let color = widget.color();
            cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
            cr.set_line_width(1.7);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            cr.translate(f64::from(width) / 2., f64::from(height) / 2.);
            if !leading {
                cr.scale(-1., 1.);
            }
            let at = position.get();
            let pi = std::f64::consts::PI;
            let turn = pi * at;
            let bounce = (turn * 0.5).sin();
            track_segment_outline(cr, -8., -7., 8., 7.);
            let _ = cr.stroke();
            let divider = -2.7 + 1.4 * bounce;
            cr.move_to(divider, -6.6);
            cr.line_to(divider, 6.6);
            let _ = cr.stroke();
            cr.translate(2.6 + 0.5 * bounce, 0.);
            cr.rotate(turn);
            cr.move_to(-1.5, -2.6);
            cr.line_to(1.1, 0.);
            cr.line_to(-1.5, 2.6);
            let _ = cr.stroke();
        });
        button.as_ref().set_child(Some(&canvas));
        Self { canvas, angle, open: Cell::new(false), revision: Rc::new(Cell::new(0)) }
    }

    pub(super) fn set_open(&self, open: bool, mode: u32) {
        if self.open.replace(open) == open {
            return;
        }
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        let target = if open { 1. } else { 0. };
        if !self.canvas.is_mapped() || !motion::enabled(mode) {
            self.angle.set(target);
            self.canvas.queue_draw();
            return;
        }
        let angle = self.angle.clone();
        let latest = self.revision.clone();
        let initial = self.angle.get();
        let start = glib::monotonic_time();
        self.canvas.add_tick_callback(move |widget, clock| {
            if latest.get() != revision {
                return glib::ControlFlow::Break;
            }
            let t = ((clock.frame_time() - start) as f64 / 385_000.).clamp(0., 1.);
            let curve = if t >= 1. || !motion::enabled(mode) {
                1.
            } else {
                let overshoot = if mode == 2 { 1.8 } else { 0.9 };
                1. + (t - 1.).powi(2) * ((overshoot + 1.) * (t - 1.) + overshoot)
            };
            angle.set(initial + (target - initial) * curve);
            widget.queue_draw();
            if t < 1. && motion::enabled(mode) {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }
}

fn track_segment_outline(cr: &gtk::cairo::Context, left: f64, top: f64, right: f64, bottom: f64) {
    let pi = std::f64::consts::FRAC_PI_2;
    let r = 1.6;
    cr.new_sub_path();
    cr.arc(right - r, top + r, r, -pi, 0.);
    cr.arc(right - r, bottom - r, r, 0., pi);
    cr.arc(left + r, bottom - r, r, pi, 2. * pi);
    cr.arc(left + r, top + r, r, 2. * pi, 3. * pi);
    cr.close_path();
}

pub(super) struct TransportFace {
    stack: gtk::Stack,
}

pub(super) fn transport_mode_icon(button: &gtk::Button, name: &str) -> gtk::Label {
    let content = vbox(1);
    content.set_valign(gtk::Align::Center);
    let icon = symbol(name);
    let dot = hbox(0);
    dot.set_halign(gtk::Align::Center);
    dot.add_css_class("transport-mode-dot");
    content.append(&icon);
    content.append(&dot);
    button.add_css_class("flat");
    button.add_css_class("transport-mode");
    button.set_child(Some(&content));
    icon
}

impl TransportFace {
    pub(super) fn new(button: &gtk::Button) -> Self {
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        stack.set_can_target(false);
        stack.add_named(&symbol("media-playback-start-symbolic"), Some("play"));
        stack.add_named(&symbol("media-playback-pause-symbolic"), Some("pause"));
        let indicator = loading_indicator(28);
        indicator.set_widget_name("player-loading-indicator");
        indicator.set_halign(gtk::Align::Center);
        indicator.set_valign(gtk::Align::Center);
        stack.add_named(&indicator, Some("loading"));
        stack.set_visible_child_name("play");
        button.set_child(Some(&stack));
        Self { stack }
    }

    pub(super) fn update(&self, playing: bool, loading: bool) {
        let name = if loading {
            "loading"
        } else if playing {
            "pause"
        } else {
            "play"
        };
        if self.stack.visible_child_name().as_deref() != Some(name) {
            self.stack.set_visible_child_name(name);
        }
    }
}
pub(super) fn lyrics_icon() -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.set_size_request(24, 24);
    icon.set_can_target(false);
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    icon.set_draw_func(|widget, cr, width, height| {
        let color = widget.color();
        cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
        cr.translate((f64::from(width) - 24.) / 2., (f64::from(height) - 24.) / 2.);
        cr.set_line_width(1.9);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        for (x1, y1, x2, y2) in [
            (3.5, 6., 12., 6.),
            (7.75, 6., 7.75, 18.),
            (13.5, 10., 19.5, 10.),
            (13.5, 14., 20.5, 14.),
            (13.5, 18., 18., 18.),
        ] {
            cr.move_to(x1, y1);
            cr.line_to(x2, y2);
        }
        let _ = cr.stroke();
    });
    icon
}

pub(super) fn row_play_button(row: &gtk::Box) -> gtk::Button {
    row.add_css_class("track-list-row");
    let button = icon_button("media-playback-start-symbolic", "Слушать трек", "flat track-play");
    let glyph = button.child().unwrap();
    let face = gtk::Overlay::new();
    button.set_child(gtk::Widget::NONE);
    face.set_child(Some(&glyph));
    let level = row_play_level();
    level.set_visible(false);
    face.add_overlay(&level);
    button.set_child(Some(&face));
    button
}

pub(super) fn set_row_playing(button: &gtk::Button, playing: bool) {
    let Some(face) = button.child().and_downcast::<gtk::Overlay>() else { return };
    let (Some(icon), Some(level)) = (face.child().and_downcast::<gtk::Label>(), face.last_child()) else { return };
    let name = if playing { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" };
    icon.set_text(glyph(name));
    let action = if playing { "Пауза" } else { "Слушать трек" };
    set_action_label(button, action);
    if playing {
        button.add_css_class("playing-level");
    } else {
        button.remove_css_class("playing-level");
    }
    level.set_visible(playing);
}

pub(super) fn row_play_level() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class("track-play-level");
    area.set_size_request(24, 24);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.set_can_target(false);
    area.set_accessible_role(gtk::AccessibleRole::Presentation);
    let elapsed = Rc::new(Cell::new(0.));
    let paint = elapsed.clone();
    area.set_draw_func(move |widget, cr, width, height| {
        let color = widget.color();
        cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
        cr.set_line_width(2.5);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        let x = f64::from(width) / 2.;
        let y = f64::from(height) / 2.;
        let phase = if widget.settings().is_gtk_enable_animations() { paint.get() } else { 0. };
        for (index, (height, speed)) in [(4., 7.), (7., 9.), (5., 8.)].into_iter().enumerate() {
            let wave = ((phase * speed + index as f64 * 1.6).sin() + 1.) * 0.5;
            let half = 1. + height * (0.25 + 0.75 * wave);
            let line = x + (index as f64 - 1.) * 5.;
            cr.move_to(line, y - half);
            cr.line_to(line, y + half);
        }
        let _ = cr.stroke();
    });
    let ticking = Rc::new(RefCell::new(None::<gtk::TickCallbackId>));
    let active = ticking.clone();
    area.connect_map(move |widget| {
        if !widget.settings().is_gtk_enable_animations() {
            return;
        }
        let elapsed = elapsed.clone();
        let start = Cell::new(None);
        let last = Cell::new(0);
        let active_tick = active.clone();
        active.replace(Some(widget.add_tick_callback(move |widget, clock| {
            if !widget.settings().is_gtk_enable_animations() {
                active_tick.borrow_mut().take();
                widget.queue_draw();
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            if now - last.get() >= 33_000 {
                last.set(now);
                let origin = start.get().unwrap_or(now);
                start.set(Some(origin));
                elapsed.set((now - origin) as f64 / 1_000_000.);
                widget.queue_draw();
            }
            glib::ControlFlow::Continue
        })));
    });
    area.connect_unmap(move |_| {
        if let Some(tick) = ticking.borrow_mut().take() {
            tick.remove();
        }
    });
    area
}

pub(super) fn loading_indicator(size: i32) -> gtk::DrawingArea {
    let indicator = gtk::DrawingArea::new();
    indicator.set_content_width(size);
    indicator.set_content_height(size);
    indicator.add_css_class("theme-painted");
    indicator.set_accessible_role(gtk::AccessibleRole::Presentation);
    let elapsed = Rc::new(Cell::new(0.));
    let painted = elapsed.clone();
    indicator.set_draw_func(move |widget, cr, width, height| {
        let seconds = if widget.settings().is_gtk_enable_animations() {
            painted.get()
        } else {
            0.
        };
        draw_loading_indicator(
            cr,
            widget.color(),
            f64::from(width),
            f64::from(height),
            seconds,
        );
    });
    let tick = Rc::new(RefCell::new(None::<gtk::TickCallbackId>));
    let active = tick.clone();
    indicator.connect_map(move |widget| {
        let elapsed = elapsed.clone();
        elapsed.set(0.);
        widget.queue_draw();
        if !widget.settings().is_gtk_enable_animations() {
            return;
        }
        let origin = Cell::new(None);
        let current = active.clone();
        *active.borrow_mut() = Some(widget.add_tick_callback(move |widget, clock| {
            if !widget.settings().is_gtk_enable_animations() {
                current.borrow_mut().take();
                widget.queue_draw();
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let start = origin.get().unwrap_or(now);
            origin.set(Some(start));
            elapsed.set((now - start) as f64 / 1_000_000.);
            widget.queue_draw();
            glib::ControlFlow::Continue
        }));
    });
    indicator.connect_unmap(move |_| {
        if let Some(tick) = tick.borrow_mut().take() {
            tick.remove();
        }
    });
    indicator
}

#[derive(serde::Deserialize)]
struct LoadingShapes {
    scale: f64,
    morphs: Vec<Vec<[[f64; 8]; 2]>>,
}

fn draw_loading_indicator(
    cr: &gtk::cairo::Context,
    color: gdk::RGBA,
    width: f64,
    height: f64,
    elapsed: f64,
) {
    use std::f64::consts::TAU;
    use std::sync::OnceLock;

    static SHAPES: OnceLock<LoadingShapes> = OnceLock::new();
    let shapes = SHAPES.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/md3-loading-morphs.json"))
            .expect("valid built-in Material 3 loading geometry")
    });
    let step = elapsed / 0.650;
    let index = step.floor() as usize % shapes.morphs.len();
    let time = step.fract() * 0.650;
    // AndroidX indeterminate loading: damping 0.6, stiffness 200, and an
    // independent clockwise rotation with a 4666 ms period.
    let frequency = 200_f64.sqrt();
    let damped = frequency * 0.8;
    let spring = 1.
        - (-0.6 * frequency * time).exp() * ((damped * time).cos() + 0.75 * (damped * time).sin());
    let progress = spring.clamp(0., 1.);
    let curves = &shapes.morphs[index];
    let interpolate =
        |pair: &[[f64; 8]; 2], i: usize| pair[0][i] + (pair[1][i] - pair[0][i]) * progress;
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for pair in curves {
        for axis in 0..2 {
            for point in (axis..8).step_by(2) {
                let coordinate = interpolate(pair, point);
                bounds[axis] = bounds[axis].min(coordinate);
                bounds[axis + 2] = bounds[axis + 2].max(coordinate);
            }
        }
    }
    let center = [(bounds[0] + bounds[2]) / 2., (bounds[1] + bounds[3]) / 2.];
    // Rotation preserves the distance to the center. A cubic remains
    // inside the hull of its control points, leaving space at every angle.
    let radius = curves.iter().flat_map(|pair| {
        (0..8).step_by(2).map(move |i| {
            (interpolate(pair, i) - center[0]).hypot(interpolate(pair, i + 1) - center[1])
        })
    }).fold(0., f64::max);
    let size = width.min(height);
    let scale = (shapes.scale * 0.85 * size / 24.).min((size / 2. - 1.) / radius);
    cr.translate(width / 2., height / 2.);
    cr.rotate(TAU * ((step.floor() + spring) / 4. + elapsed / 4.666));
    cr.scale(scale, scale);
    cr.translate(-center[0], -center[1]);
    if let Some(pair) = curves.first() {
        cr.move_to(interpolate(pair, 0), interpolate(pair, 1));
    }
    for pair in curves {
        cr.curve_to(
            interpolate(pair, 2),
            interpolate(pair, 3),
            interpolate(pair, 4),
            interpolate(pair, 5),
            interpolate(pair, 6),
            interpolate(pair, 7),
        );
    }
    cr.close_path();
    cr.set_source_rgba(
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        color.alpha().into(),
    );
    let _ = cr.fill();
}

#[derive(Clone, Copy)]
pub(super) enum Bar {
    Progress,
    Volume,
}

pub(super) const SEEK_STYLES: &[&str] =
    &["Material 3 · XS", "Тонкая линия", "Волна", "Material 3 · S"];

/// GtkScale owns input and accessibility. The same painter serves the player and preview.
pub(super) fn slider(scale: &gtk::Scale, timeline: &timeline::Timeline) -> gtk::Overlay {
    let root = gtk::Overlay::new();
    root.add_css_class("audio-control");
    let canvas = &timeline.canvas;
    canvas.add_css_class("theme-painted");
    canvas.set_content_height(SLIDER_HEIGHT);
    canvas.set_hexpand(true);
    root.set_child(Some(canvas));
    scale.set_opacity(0.001);
    scale.set_height_request(SLIDER_HEIGHT);
    scale.update_property(&[gtk::accessible::Property::Label("Позиция воспроизведения")]);
    root.add_overlay(scale);
    root.set_measure_overlay(scale, true);
    let fraction = timeline.fraction.clone();
    let repaint = canvas.downgrade();
    scale.connect_has_focus_notify(move |_| {
        if let Some(canvas) = repaint.upgrade() {
            canvas.queue_draw();
        }
    });
    let scale = scale.downgrade();
    canvas.set_draw_func(move |widget, cr, w, h| {
        let focused = scale
            .upgrade()
            .is_some_and(|scale| scale.has_visible_focus());
        draw_progress(widget, cr, w, h, fraction.get(), focused, Bar::Progress);
    });
    root
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Bars {
    progress: u32,
    volume: u32,
    amplitude: f64,
    wavelength: f64,
    wave_speed: f64,
}

impl Bars {
    pub(super) fn from_settings(settings: &Value, progress: u32) -> Self {
        let option = |key: &str, fallback: usize| {
            settings[key]
                .as_u64()
                .filter(|value| *value < 3)
                .map_or(fallback, |value| value as usize)
        };
        Self {
            progress,
            volume: settings["volume_style"]
                .as_u64()
                .filter(|value| *value < 4)
                .map_or(1, |value| value as u32),
            amplitude: [2., 4., 7.][option("wave_height", 1)],
            wavelength: [22., 32., 48.][option("wave_length", 1)],
            wave_speed: [0., 28., 52.][option("wave_speed", 1)],
        }
    }

    fn variant(self, bar: Bar) -> u32 {
        match bar {
            Bar::Progress => self.progress,
            Bar::Volume => self.volume,
        }
    }

    pub(super) fn install(self) -> bool {
        BARS.with(|bars| bars.replace(self) != self)
    }
}

thread_local! {
    static BARS: Cell<Bars> = Cell::new(Bars {
        progress: 0, volume: 1, amplitude: 4., wavelength: 32., wave_speed: 28.,
    });
    static PHASE: Cell<f64> = const { Cell::new(0.) };
    static WAVE_TWEEN: Cell<(bool, i64, f64)> = const { Cell::new((false, 0, 0.)) };
    static WAVE_LEVEL: Cell<f64> = const { Cell::new(0.) };
}

pub(super) fn repaint_wave(ui: &Ui, moving: bool, frame: i64) -> bool {
    let options = BARS.get();
    let animate = motion::enabled(ui.motion_mode.get());
    let uses_wave = options.progress == 2 || options.volume == 2;
    let active = moving && animate && uses_wave;
    let target = if active { 1. } else { 0. };
    let current = WAVE_LEVEL.get();
    let (previous_active, mut start, mut from) = WAVE_TWEEN.get();
    if active != previous_active {
        start = frame;
        from = current;
        WAVE_TWEEN.set((active, start, from));
    }
    let progress = ((frame - start) as f64 / if active { 320_000. } else { 360_000. }).clamp(0., 1.);
    let level = if !animate || progress == 1. {
        target
    } else {
        let eased = if active { 1. - (1. - progress).powi(3) } else { progress * progress * (3. - 2. * progress) };
        from + (target - from) * eased
    };
    WAVE_LEVEL.set(level);
    let phase_moves = animate && uses_wave && options.wave_speed > 0. && level > 0.;
    let delta = ui.wave_frame.replace(phase_moves.then_some(frame)).map_or(0., |previous| {
        ((frame - previous) as f64 / 1_000_000.).clamp(0., 0.05)
    });
    if phase_moves {
        PHASE.set((PHASE.get() + options.wave_speed * delta * level) % options.wavelength);
    }
    let changed = phase_moves || level != current;
    if changed && options.progress == 2 {
        ui.timeline.canvas.queue_draw();
    }
    if changed && options.volume == 2
        && let Some(canvas) = ui
            .volume_control
            .parent()
            .and_downcast::<gtk::Overlay>()
            .and_then(|overlay| overlay.child())
    {
        canvas.queue_draw();
    }
    phase_moves || level != target
}

pub(super) fn progress_preview(bar: Bar) -> gtk::DrawingArea {
    let canvas = gtk::DrawingArea::new();
    canvas.add_css_class("theme-painted");
    canvas.add_css_class("slider-preview");
    canvas.set_content_width(180);
    canvas.set_content_height(SLIDER_HEIGHT);
    canvas.set_hexpand(matches!(bar, Bar::Progress));
    if matches!(bar, Bar::Volume) {
        canvas.set_halign(gtk::Align::Start);
    }
    let ticking = Rc::new(Cell::new(false));
    canvas.set_draw_func(move |widget, cr, w, h| {
        draw_progress(widget, cr, w, h, 0.58, false, bar);
        if preview_animated(widget, bar) && !ticking.replace(true) {
            let ticking = ticking.clone();
            widget.add_tick_callback(move |widget, _| {
                if !preview_animated(widget, bar) {
                    ticking.set(false);
                    return glib::ControlFlow::Break;
                }
                widget.queue_draw();
                glib::ControlFlow::Continue
            });
        }
    });
    canvas
}

fn preview_animated(widget: &gtk::DrawingArea, bar: Bar) -> bool {
    let options = BARS.get();
    widget.is_mapped()
        && options.variant(bar) == 2
        && options.wave_speed > 0.
        && motion::enabled(1)
        && widget
            .ancestor(gtk::ScrolledWindow::static_type())
            .is_none_or(|scroll| {
                widget.compute_bounds(&scroll).is_some_and(|bounds| {
                    bounds.y() < scroll.height() as f32 && bounds.y() + bounds.height() > 0.
                })
            })
}

pub(super) fn test_state() -> Value {
    let bars = BARS.get();
    json!({"progress":bars.progress, "volume":bars.volume, "phase":PHASE.get(), "wave_level": WAVE_LEVEL.get()})
}

pub(super) fn fraction(painter: &gtk::DrawingArea, input: &gtk::Scale, x: f64) -> f64 {
    let point = gtk::graphene::Point::new(x as f32, 0.);
    let x = input
        .compute_point(painter, &point)
        .map_or(x, |point| f64::from(point.x()));
    ((x - SEEK_INSET) / (painter.width() as f64 - 2. * SEEK_INSET).max(1.)).clamp(0., 1.)
}

#[allow(deprecated)]
fn draw_progress(
    canvas: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    w: i32,
    h: i32,
    ratio: f64,
    focused: bool,
    bar: Bar,
) {
    let options = BARS.get();
    let style = options.variant(bar);
    let width = w as f64;
    if width <= SEEK_INSET * 2. {
        return;
    }
    let start = SEEK_INSET;
    let end = width - SEEK_INSET;
    let x = start + (end - start) * ratio.clamp(0., 1.);
    let y = h as f64 / 2.;
    let context = canvas.style_context();
    let color = |name: &str| context.lookup_color(name).unwrap_or(gdk::RGBA::WHITE);
    let active = if canvas
        .root()
        .and_downcast::<gtk::Window>()
        .is_some_and(|root| root.has_css_class("player-tonal"))
    {
        color("hm_on_secondary_container")
    } else {
        color("hm_primary")
    };
    let inactive = if canvas
        .root()
        .and_downcast::<gtk::Window>()
        .is_some_and(|root| root.has_css_class("player-tonal"))
    {
        color("hm_surface_container_highest")
    } else {
        color("hm_secondary_container")
    };
    let tint = |c: gdk::RGBA| {
        cr.set_source_rgba(
            c.red().into(),
            c.green().into(),
            c.blue().into(),
            c.alpha().into(),
        )
    };
    let thickness: f64 = match style {
        1 | 2 => 4.,
        3 => 24.,
        _ => 16.,
    };
    let gap = 8.;
    let track_start = 2.;
    let track_end = width - track_start;
    let left_end = x - gap;
    let right_start = x + gap;
    if ratio > 0. && left_end > track_start {
        tint(active);
        if matches!(style, 1 | 2) {
            cr.set_line_width(thickness);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            let length = (left_end - track_start - thickness).max(0.);
            cr.move_to(track_start + thickness / 2., y);
            let phase = if canvas.has_css_class("slider-preview")
                && gtk::Settings::default()
                    .is_some_and(|settings| settings.is_gtk_enable_animations())
            {
                (glib::monotonic_time() as f64 / 1_000_000. * options.wave_speed)
                    % options.wavelength
            } else {
                PHASE.get()
            };
            let amplitude = if style == 1 {
                0.
            } else if canvas.has_css_class("slider-preview") {
                options.amplitude
            } else {
                options.amplitude * WAVE_LEVEL.get()
            };
            let steps = if amplitude == 0. {
                1
            } else {
                (length / 2.5).ceil().clamp(1., 800.) as u32
            };
            for step in 1..=steps {
                let d = length * f64::from(step) / f64::from(steps);
                let envelope = (d.min(length - d) / 6.).clamp(0., 1.);
                cr.line_to(
                    track_start + thickness / 2. + d,
                    y + amplitude
                        * envelope
                        * ((d - phase) * std::f64::consts::TAU / options.wavelength).sin(),
                );
            }
            let _ = cr.stroke();
        } else {
            track_segment(cr, track_start, left_end, y, thickness, 8., 2.);
        }
    }
    if ratio < 1. && right_start < track_end {
        tint(inactive);
        track_segment(cr, right_start, track_end, y, thickness, 2., 8.);
        if end - right_start >= 4. {
            tint(active);
            cr.arc(end, y, 2., 0., std::f64::consts::TAU);
            let _ = cr.fill();
        }
    }
    if focused {
        cr.set_source_rgba(
            active.red().into(),
            active.green().into(),
            active.blue().into(),
            0.15,
        );
        track_segment(cr, x - 7., x + 7., y, h as f64, 6., 6.);
    }
    tint(active);
    let handle_height = if style == 1 || style == 2 {
        24.
    } else {
        f64::from(h.min(SLIDER_HEIGHT))
    };
    track_segment(cr, x - 2., x + 2., y, handle_height, 2., 2.);
}

/// Inner and outer corners have separate radii, including at the slider endpoints.
fn track_segment(
    cr: &gtk::cairo::Context,
    left: f64,
    right: f64,
    y: f64,
    height: f64,
    left_radius: f64,
    right_radius: f64,
) {
    let cap = ((right - left) / 2.).min(height / 2.);
    let a = left_radius.min(cap);
    let b = right_radius.min(cap);
    let top = y - height / 2.;
    let bottom = y + height / 2.;
    let q = std::f64::consts::FRAC_PI_2;
    cr.new_sub_path();
    cr.arc(right - b, top + b, b, -q, 0.);
    cr.arc(right - b, bottom - b, b, 0., q);
    cr.arc(left + a, bottom - a, a, q, q * 2.);
    cr.arc(left + a, top + a, a, q * 2., q * 3.);
    cr.close_path();
    let _ = cr.fill();
}

pub(super) fn volume_wheel_step() -> u32 {
    read_pref("volume_wheel_step").as_u64().unwrap_or(5).clamp(1, 15) as u32
}

pub(super) fn volume(scale: &gtk::Scale) -> gtk::Overlay {
    let root = gtk::Overlay::new();
    root.add_css_class("audio-control");
    root.set_size_request(100, SLIDER_HEIGHT);
    root.set_hexpand(true);
    let canvas = gtk::DrawingArea::new();
    canvas.set_content_width(100);
    canvas.set_hexpand(true);
    canvas.add_css_class("theme-painted");
    canvas.set_content_height(SLIDER_HEIGHT);
    root.set_child(Some(&canvas));
    scale.set_opacity(0.001);
    scale.set_width_request(100);
    scale.set_hexpand(true);
    scale.set_height_request(SLIDER_HEIGHT);
    root.add_overlay(scale);
    root.set_measure_overlay(scale, true);
    // Claim primary pointer sequences before GtkRange's stepper/auto-repeat.
    // GestureDrag keeps the pointer grab through both edges and release outside.
    let drag = gtk::GestureDrag::new();
    drag.set_button(1);
    drag.set_propagation_phase(gtk::PropagationPhase::Capture);
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    let input = scale.downgrade();
    wheel.connect_scroll(move |wheel, _, dy| {
        if let Some(scale) = input.upgrade() {
            let steps = if wheel.unit() == gdk::ScrollUnit::Surface { dy / 40. } else { dy };
            scale.set_value(scale.value() - steps * f64::from(volume_wheel_step()));
        }
        glib::Propagation::Stop
    });
    root.add_controller(wheel);
    let weak = scale.downgrade();
    let painter = canvas.downgrade();
    drag.connect_drag_begin(move |g, x, _| {
        g.set_state(gtk::EventSequenceState::Claimed);
        if let (Some(scale), Some(canvas)) = (weak.upgrade(), painter.upgrade()) {
            scale.grab_focus();
            scale.set_value(fraction(&canvas, &scale, x) * scale.adjustment().upper());
        }
    });
    let weak = scale.downgrade();
    let painter = canvas.downgrade();
    drag.connect_drag_update(move |g, dx, _| {
        if let (Some(scale), Some(canvas), Some((start, _))) =
            (weak.upgrade(), painter.upgrade(), g.start_point())
        {
            scale.set_value(fraction(&canvas, &scale, start + dx) * scale.adjustment().upper());
        }
    });
    scale.add_controller(drag);
    let weak = scale.downgrade();
    canvas.set_draw_func(move |widget, cr, w, h| {
        if let Some(scale) = weak.upgrade() {
            let ratio = scale.value() / scale.adjustment().upper().max(1.);
            draw_progress(
                widget,
                cr,
                w,
                h,
                ratio,
                scale.has_visible_focus(),
                Bar::Volume,
            );
        }
    });
    let painter = canvas.downgrade();
    scale.connect_value_changed(move |_| {
        if let Some(canvas) = painter.upgrade() {
            canvas.queue_draw();
        }
    });
    let painter = canvas.downgrade();
    scale.connect_has_focus_notify(move |_| {
        if let Some(canvas) = painter.upgrade() {
            canvas.queue_draw();
        }
    });
    scale
        .adjustment()
        .connect_changed(move |_| canvas.queue_draw());
    root
}

use super::*;

pub(super) const SEEK_INSET: f64 = 12.;
pub(super) const SLIDER_HEIGHT: i32 = 44;
// Geometry and motion reference: exteraGram v13.2.2 WavySeekBar.
const WAVE_INSET: f64 = 2.;
const WAVE_STROKE: f64 = 4.;
const WAVE_HANDLE: f64 = 4.;
const WAVE_AMPLITUDE: f64 = 3.;
const WAVE_LENGTH: f64 = 40.;
const WAVE_SPEED: f64 = 24.;
const PLAY_PAUSE_DURATION_US: f64 = 300_000.;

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
    icon: gtk::DrawingArea,
    playing: Rc<Cell<bool>>,
    progress: Rc<Cell<f64>>,
    ticking: Rc<Cell<bool>>,
}

pub(super) struct TrackControls {
    pub row: gtk::Box,
    pub previous: gtk::Button,
    pub play: gtk::Button,
    pub next: gtk::Button,
    pub face: TransportFace,
}

impl TrackControls {
    pub(super) fn new(prefix: &str) -> Self {
        let row = hbox(0);
        let previous = icon_button("media-skip-backward-symbolic", "Предыдущий трек", "flat");
        let play = icon_button("media-playback-start-symbolic", "Воспроизвести", "primary large-play");
        let next = icon_button("media-skip-forward-symbolic", "Следующий трек", "flat");
        play.set_widget_name(&format!("{prefix}-play"));
        let face = TransportFace::new(&play);
        row.append(&previous);
        row.append(&play);
        row.append(&next);
        link_transport_controls(&row, &play, &previous, &next, prefix);
        Self { row, previous, play, next, face }
    }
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

fn link_transport_controls(
    row: &gtk::Box, play: &gtk::Button, previous: &gtk::Button, next: &gtk::Button, prefix: &str,
) {
    row.add_css_class("track-controls");
    for (button, alignment, direction, forward) in [
        (previous, gtk::Align::Start, "previous", false),
        (next, gtk::Align::End, "next", true),
    ] {
        keep_transport_rest_after_click(button);
        button.set_widget_name(&format!("{prefix}-{direction}"));
        button.add_css_class(&format!("transport-{direction}"));
        let icon = skip_icon(button, forward);
        let face = hbox(0);
        face.set_widget_name(&format!("{prefix}-{direction}-face"));
        face.add_css_class("transport-skip-face");
        face.set_halign(alignment);
        face.set_valign(gtk::Align::Center);
        face.set_can_target(false);
        icon.set_halign(gtk::Align::Center);
        icon.set_hexpand(true);
        face.append(&icon);
        button.add_css_class("transport-skip");
        button.set_child(Some(&face));
    }

    let (row, play_ref, previous_ref, next_ref) =
        (row.downgrade(), play.downgrade(), previous.downgrade(), next.downgrade());
    let sync = move |_: &gtk::Button| {
        let (Some(row), Some(play), Some(previous), Some(next)) =
            (row.upgrade(), play_ref.upgrade(), previous_ref.upgrade(), next_ref.upgrade())
        else { return };
        let under_pointer = |button: &gtk::Button| {
            let state = button.state_flags();
            state.contains(gtk::StateFlags::PRELIGHT) && !state.contains(gtk::StateFlags::INSENSITIVE)
        };
        let hover = |button: &gtk::Button| {
            under_pointer(button) && !button.state_flags().contains(gtk::StateFlags::ACTIVE)
                && !button.has_css_class("transport-activated")
        };
        let previous_hit = under_pointer(&previous) && !under_pointer(&play);
        let next_hit = under_pointer(&next) && !under_pointer(&play) && !previous_hit;
        for (class, active) in [
            ("transport-track-playing", play.has_css_class("transport-playing")),
            ("transport-hover-play", hover(&play)),
            ("transport-hit-previous", previous_hit),
            ("transport-hit-next", next_hit),
            ("transport-hover-skip", (previous_hit && hover(&previous)) || (next_hit && hover(&next))),
        ] {
            if active {
                row.add_css_class(class);
            } else {
                row.remove_css_class(class);
            }
        }
    };
    for button in [previous, play, next] {
        let sync_flags = sync.clone();
        button.connect_state_flags_changed(move |button, _| sync_flags(button));
        button.connect_css_classes_notify(sync.clone());
    }
}

fn transport_icon_motion(widget: &impl IsA<gtk::Widget>) -> bool {
    motion::enabled(1) && widget.root().and_downcast::<gtk::Window>()
        .is_none_or(|root| !root.has_css_class("transport-no-icon-motion"))
}

fn keep_transport_rest_after_click(button: &gtk::Button) {
    button.connect_state_flags_changed(|button, _| {
        if !button.state_flags().contains(gtk::StateFlags::PRELIGHT) {
            button.remove_css_class("transport-activated");
        }
    });
    button.connect_clicked(|button| {
        // Return to the resting shape until the pointer enters again.
        if button.state_flags().contains(gtk::StateFlags::PRELIGHT) {
            button.add_css_class("transport-activated");
        }
    });
}

fn skip_icon(button: &gtk::Button, forward: bool) -> gtk::DrawingArea {
    // The reference plays a 25-frame (60 Hz) handoff between two triangles.
    const DURATION_US: i64 = 416_667;
    let icon = gtk::DrawingArea::new();
    icon.set_content_width(24);
    icon.set_content_height(24);
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    let start = Rc::new(Cell::new(None::<i64>));
    let paint = start.clone();
    icon.set_draw_func(move |widget, cr, width, height| {
        let color = widget.color();
        let t = paint.get().filter(|_| transport_icon_motion(widget)).map_or(1., |start| {
            (glib::monotonic_time() - start) as f64 / DURATION_US as f64
        });
        cr.translate(f64::from(width) / 2., f64::from(height) / 2.);
        if forward {
            cr.scale(-1., 1.);
        }
        cr.set_line_width(1.7);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        let ink = |alpha| cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), alpha);
        let alpha = f64::from(color.alpha());
        ink(alpha);
        cr.move_to(-5., -4.5);
        cr.line_to(-5., 4.5);
        let _ = cr.stroke();
        cr.rectangle(-3.8, -8., 13., 16.);
        cr.clip();
        let ease = |part: f64| 1. - (1. - part.clamp(0., 1.)).powi(3);
        let triangle = |x: f64, scale: f64, opacity: f64| {
            ink(alpha * opacity);
            cr.move_to(x - 2.7 * scale, 0.);
            cr.line_to(x + 3.7 * scale, -4. * scale);
            cr.line_to(x + 3.7 * scale, 4. * scale);
            cr.close_path();
            let _ = cr.stroke();
        };
        if t < 0.60 {
            let out = ease(t / 0.60);
            triangle(-8. * out, 1. - 0.6 * out, 1.);
        }
        if t >= 0.16 {
            let incoming = ease((t - 0.16) / 0.44);
            let settle = ease((t - 0.60) / 0.40);
            triangle(6. * (1. - incoming) - 0.8 * incoming * (1. - settle),
                     0.26 + 0.74 * incoming, ((t - 0.16) / 0.20).min(1.));
        }
    });
    let weak = icon.downgrade();
    button.connect_clicked(move |_| {
        let Some(icon) = weak.upgrade().filter(|icon| icon.is_mapped() && transport_icon_motion(icon)) else { return };
        if start.replace(Some(glib::monotonic_time())).is_none() {
            let start = start.clone();
            icon.add_tick_callback(move |icon, clock| {
                let keep = transport_icon_motion(icon)
                    && start.get().is_some_and(|start| clock.frame_time() - start < DURATION_US);
                if !keep {
                    start.set(None);
                }
                icon.queue_draw();
                if keep { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
            });
        }
        icon.queue_draw();
    });
    icon
}

impl TransportFace {
    pub(super) fn new(button: &gtk::Button) -> Self {
        button.add_css_class("transport-button");
        keep_transport_rest_after_click(button);
        let stack = gtk::Stack::new();
        stack.set_widget_name(&format!("{}-face", button.widget_name()));
        stack.add_css_class("transport-face");
        stack.set_halign(gtk::Align::Center);
        stack.set_valign(gtk::Align::Center);
        stack.set_can_target(false);
        let icon = gtk::DrawingArea::new();
        icon.set_content_width(28);
        icon.set_content_height(28);
        icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let progress = Rc::new(Cell::new(0.));
        let paint = progress.clone();
        icon.set_draw_func(move |widget, cr, width, height| {
            let color = widget.color();
            cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
            cr.translate(f64::from(width) / 2., f64::from(height) / 2.);
            draw_play_pause(cr, paint.get());
        });
        stack.add_named(&icon, Some("icon"));
        let indicator = loading_indicator(28);
        indicator.set_widget_name("player-loading-indicator");
        indicator.set_halign(gtk::Align::Center);
        indicator.set_valign(gtk::Align::Center);
        stack.add_named(&indicator, Some("loading"));
        stack.set_visible_child_name("icon");
        button.set_child(Some(&stack));
        Self { stack, icon, playing: Rc::new(Cell::new(false)), progress, ticking: Rc::new(Cell::new(false)) }
    }

    pub(super) fn bounds(&self, window: &impl IsA<gtk::Widget>) -> Option<gtk::graphene::Rect> {
        self.stack.compute_bounds(window)
    }

    pub(super) fn update(&self, playing: bool, loading: bool) {
        let name = if loading { "loading" } else { "icon" };
        let previous_child = self.stack.visible_child_name();
        if previous_child.as_deref() != Some(name) {
            self.stack.set_visible_child_name(name);
        }
        let changed = self.playing.replace(playing) != playing;
        if loading || previous_child.as_deref() == Some("loading") || !transport_icon_motion(&self.icon) || !self.icon.is_mapped() {
            let progress = f64::from(playing);
            if self.progress.replace(progress) != progress {
                self.icon.queue_draw();
            }
        } else if changed && !self.ticking.replace(true) {
            let playing = self.playing.clone();
            let progress = self.progress.clone();
            let ticking = self.ticking.clone();
            let previous = Cell::new(glib::monotonic_time());
            self.icon.add_tick_callback(move |icon, clock| {
                let target = f64::from(playing.get());
                let time = clock.frame_time().max(previous.get());
                let elapsed = time - previous.replace(time);
                let step = elapsed as f64 / PLAY_PAUSE_DURATION_US;
                let value = progress.get();
                let next = if transport_icon_motion(icon) && icon.is_mapped() {
                    value + (target - value).clamp(-step, step)
                } else {
                    target
                };
                progress.set(next);
                icon.queue_draw();
                if next == target {
                    ticking.set(false);
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        }
    }
}

// exteraGram's PlayPauseDrawable rotates two mirrored halves as they open into pause bars.
fn draw_play_pause(cr: &gtk::cairo::Context, progress: f64) {
    let smooth = |t: f64| {
        let t = t.clamp(0., 1.);
        t * t * (3. - 2. * t)
    };
    let turn = -5. * smooth(progress / 0.2) + 95. * smooth((progress - 0.2) / 0.768);
    let shape = smooth((progress - 0.18) / 0.59);
    let half_width = 8. + shape * 2.;
    let top = -8.;
    let tip = -0.5 - shape * 7.5;
    let inner = -2.7 * smooth((progress - 0.53) / 0.24);
    let tip_radius = ((inner - tip) / 2.).min(1.3);
    let corner = 1.3;
    cr.translate(1. - progress, 0.);
    cr.rotate(turn.to_radians());
    for sign in [1., -1.] {
        cr.move_to(-half_width + corner, inner * sign);
        cr.line_to(half_width - tip_radius, inner * sign);
        cr.curve_to(half_width, inner * sign, half_width, inner * sign, half_width, (inner - tip_radius) * sign);
        cr.line_to(half_width, (tip + tip_radius) * sign);
        cr.curve_to(half_width, tip * sign, half_width, tip * sign, half_width - tip_radius, tip * sign);
        cr.line_to(-half_width + corner, top * sign);
        cr.curve_to(-half_width, top * sign, -half_width, top * sign, -half_width, (top + corner) * sign);
        cr.line_to(-half_width, (inner - corner) * sign);
        cr.curve_to(-half_width, inner * sign, -half_width, inner * sign, -half_width + corner, inner * sign);
        cr.close_path();
    }
    let _ = cr.fill();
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RowPlayback {
    Idle,
    Loading,
    Playing,
}

pub(super) fn row_play_button(row: &gtk::Box) -> gtk::Button {
    row.add_css_class("track-list-row");
    let button = icon_button("media-playback-start-symbolic", "Слушать трек", "flat track-play");
    let glyph = button.child().unwrap();
    let face = gtk::Overlay::new();
    button.set_child(gtk::Widget::NONE);
    face.set_child(Some(&glyph));
    let status = gtk::Stack::new();
    status.set_halign(gtk::Align::Center);
    status.set_valign(gtk::Align::Center);
    status.set_can_target(false);
    status.add_named(&row_play_level(), Some("playing"));
    let loading = loading_indicator(24);
    loading.set_widget_name("track-row-loading-indicator");
    loading.add_css_class("track-play-loading");
    status.add_named(&loading, Some("loading"));
    status.set_visible(false);
    face.add_overlay(&status);
    button.set_child(Some(&face));
    button
}

pub(super) fn set_row_playback(button: &gtk::Button, state: RowPlayback) {
    let Some(face) = button.child().and_downcast::<gtk::Overlay>() else { return };
    let (Some(icon), Some(status)) = (
        face.child().and_downcast::<gtk::Label>(),
        face.last_child().and_downcast::<gtk::Stack>(),
    ) else { return };
    let name = if state == RowPlayback::Idle { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" };
    icon.set_text(glyph(name));
    let (action, indicator) = match state {
        RowPlayback::Idle => ("Слушать трек", None),
        RowPlayback::Loading => ("Загрузка · Пауза", Some("loading")),
        RowPlayback::Playing => ("Пауза", Some("playing")),
    };
    set_action_label(button, action);
    for (class, visible) in [
        ("playing-level", state == RowPlayback::Playing),
        ("loading-level", state == RowPlayback::Loading),
    ] {
        if visible {
            button.add_css_class(class);
        } else {
            button.remove_css_class(class);
        }
    }
    if let Some(indicator) = indicator {
        status.set_visible_child_name(indicator);
    }
    status.set_visible(indicator.is_some());
}

pub(super) fn set_row_command(button: &gtk::Button, name: &str, action: &str) {
    set_row_playback(button, RowPlayback::Idle);
    if let Some(icon) = button.child().and_downcast::<gtk::Overlay>()
        .and_then(|face| face.child()).and_downcast::<gtk::Label>() {
        icon.set_text(glyph(name));
    }
    set_action_label(button, action);
}

fn row_play_level() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_widget_name("track-row-playing-level");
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
        draw_progress(widget, cr, w, h, fraction.get(), focused, Bar::Progress, None);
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
    wave_transition_speed: f64,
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
            amplitude: [2., WAVE_AMPLITUDE, 7.][option("wave_height", 1)],
            wavelength: [22., WAVE_LENGTH, 48.][option("wave_length", 1)],
            wave_speed: [0., WAVE_SPEED, 52.][option("wave_speed", 1)],
            wave_transition_speed: [0.65, 1., 1.7][option("wave_transition_speed", 1)],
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
        progress: 0, volume: 1, amplitude: WAVE_AMPLITUDE, wavelength: WAVE_LENGTH,
        wave_speed: WAVE_SPEED, wave_transition_speed: 1.,
    });
    static PROGRESS_WAVE: Cell<WaveMotion> = const { Cell::new(WaveMotion::new()) };
    static VOLUME_WAVE: Cell<WaveMotion> = const { Cell::new(WaveMotion::new()) };
}

#[derive(Clone, Copy)]
struct WaveSpring {
    value: f64,
    target: f64,
    from: f64,
    start: i64,
    speed: f64,
}

impl WaveSpring {
    const fn new(value: f64) -> Self {
        Self { value, target: value, from: value, start: 0, speed: 1. }
    }

    fn update(
        &mut self,
        target: f64,
        frame: i64,
        animate: bool,
        stiffness: f64,
        damping: f64,
        speed: f64,
    ) -> bool {
        if target != self.target || speed != self.speed {
            self.target = target;
            self.from = self.value;
            self.start = frame;
            self.speed = speed;
        }
        let time = (frame - self.start) as f64 * speed / 1_000_000.;
        if !animate || self.from == target || time >= 0.5 {
            self.value = target;
            self.from = target;
            return false;
        }
        let t = stiffness.sqrt() * time;
        let decay = (-damping * t).exp();
        let response = if damping == 1. {
            decay * (1. + t)
        } else {
            let frequency = (1. - damping * damping).sqrt();
            let angle = frequency * t;
            decay * (angle.cos() + damping / frequency * angle.sin())
        };
        self.value = target + (self.from - target) * response;
        true
    }
}

#[derive(Clone, Copy)]
struct WaveMotion {
    phase: f64,
    frame: Option<i64>,
    amplitude: WaveSpring,
    handle: WaveSpring,
}

impl WaveMotion {
    const fn new() -> Self {
        Self {
            phase: 0.,
            frame: None,
            amplitude: WaveSpring::new(0.),
            handle: WaveSpring::new(WAVE_HANDLE),
        }
    }

    fn update(
        &mut self,
        options: Bars,
        bar: Bar,
        playing: bool,
        dragging: bool,
        animate: bool,
        frame: i64,
    ) -> bool {
        let target = if playing && animate { options.amplitude } else { 0. };
        let speed = match bar {
            Bar::Progress => options.wave_transition_speed,
            Bar::Volume => 1.,
        };
        let amplitude = self.amplitude.update(target, frame, animate, 260., 1., speed);
        let handle = self.handle.update(if dragging { 2. } else { WAVE_HANDLE }, frame, animate, 800., 0.6, 1.);
        let moving = playing && options.wave_speed > 0. && self.amplitude.value > 0.;
        let previous = std::mem::replace(&mut self.frame, moving.then_some(frame));
        if moving && let Some(previous) = previous {
            let dt = ((frame - previous) as f64 / 1_000_000.).clamp(0., 0.05);
            self.phase = (self.phase + options.wave_speed * dt) % options.wavelength;
        }
        moving || amplitude || handle
    }
}

pub(super) fn repaint_wave(
    ui: &Ui,
    progress_playing: bool,
    volume_playing: bool,
    dragging: bool,
    frame: i64,
) -> bool {
    let options = BARS.get();
    let animate = motion::enabled(ui.motion_mode.get());
    let update = |state: &Cell<WaveMotion>, bar, playing, dragging| {
        let original = state.get();
        let mut wave = original;
        let enabled = options.variant(bar) == 2;
        let running = wave.update(options, bar, playing, dragging, animate && enabled, frame);
        state.set(wave);
        let changed = enabled && (original.phase != wave.phase
            || original.amplitude.value != wave.amplitude.value
            || original.handle.value != wave.handle.value);
        (running, changed)
    };
    let (progress, progress_changed) =
        PROGRESS_WAVE.with(|wave| update(wave, Bar::Progress, progress_playing, dragging));
    if progress_changed {
        ui.timeline.canvas.queue_draw();
    }
    let (volume, volume_changed) =
        VOLUME_WAVE.with(|wave| update(wave, Bar::Volume, volume_playing, false));
    if volume_changed
        && let Some(canvas) = ui.volume_control.parent()
            .and_downcast::<gtk::Overlay>()
            .and_then(|overlay| overlay.child())
    {
        canvas.queue_draw();
    }
    progress || volume
}

pub(super) fn player_preview(playing: Rc<Cell<bool>>, volume: &gtk::DrawingArea) -> gtk::Box {
    let sample = vbox(2);
    sample.add_css_class("player");
    sample.add_css_class("player-preview");
    sample.add_css_class("interactive-player-preview");
    let TrackControls { row, play, previous, next, face } = TrackControls::new("preview-player");
    row.set_halign(gtk::Align::Center);
    let track = Rc::new(Cell::new(1_i32));
    let caption = label("Трек 2 из 3", "small muted");
    caption.set_widget_name("preview-player-track");
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 1., 0.01);
    scale.set_widget_name("preview-player-seek");
    scale.set_value(0.42);
    let progress = player_preview_progress(&scale, playing.clone());
    let painter = progress.child().unwrap().downgrade();
    let update_play = move |play: &gtk::Button, active| {
        if active {
            play.add_css_class("transport-playing");
        } else {
            play.remove_css_class("transport-playing");
        }
        face.update(active, false);
        set_action_label(play, if active { "Пауза" } else { "Воспроизвести" });
    };
    update_play(&play, true);
    let volume = volume.downgrade();
    play.connect_clicked(move |play| {
        let active = !playing.get();
        playing.set(active);
        update_play(play, active);
        if let Some(painter) = painter.upgrade() {
            painter.queue_draw();
        }
        if let Some(volume) = volume.upgrade() {
            volume.queue_draw();
        }
    });
    for (button, step) in [(previous, -1), (next, 1)] {
        let (track, caption, scale) = (track.clone(), caption.clone(), scale.clone());
        button.connect_clicked(move |_| {
            let index = (track.get() + step).rem_euclid(3);
            track.set(index);
            caption.set_text(&format!("Трек {} из 3", index + 1));
            scale.set_value(0.);
        });
    }
    sample.append(&row);
    sample.append(&caption);
    sample.append(&progress);
    sample
}

fn player_preview_progress(
    scale: &gtk::Scale,
    playing: Rc<Cell<bool>>,
) -> gtk::Overlay {
    let root = gtk::Overlay::new();
    root.add_css_class("audio-control");
    let canvas = gtk::DrawingArea::new();
    canvas.set_widget_name("preview-player-progress");
    canvas.add_css_class("theme-painted");
    canvas.set_content_width(180);
    canvas.set_content_height(SLIDER_HEIGHT);
    canvas.set_hexpand(true);
    root.set_child(Some(&canvas));
    scale.set_draw_value(false);
    scale.set_opacity(0.001);
    scale.set_height_request(SLIDER_HEIGHT);
    scale.update_property(&[gtk::accessible::Property::Label("Позиция в предпросмотре")]);
    root.add_overlay(scale);
    root.set_measure_overlay(scale, true);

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
    let seek = gtk::GestureClick::new();
    seek.set_button(1);
    seek.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_scale = scale.downgrade();
    let painter = canvas.downgrade();
    seek.connect_pressed(move |gesture, _, x, _| {
        if let (Some(scale), Some(canvas)) = (weak_scale.upgrade(), painter.upgrade()) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            scale.grab_focus();
            scale.set_value(fraction(&canvas, &scale, x, Bar::Progress));
        }
    });
    scale.add_controller(seek);
    canvas.connect_map(|canvas| canvas.queue_draw());

    let input = scale.downgrade();
    let wave = Cell::new(WaveMotion {
        amplitude: WaveSpring::new(BARS.get().amplitude),
        ..WaveMotion::new()
    });
    let wave_running = Rc::new(Cell::new(false));
    let ticking = Rc::new(Cell::new(false));
    canvas.set_draw_func(move |widget, cr, w, h| {
        let Some(scale) = input.upgrade() else { return };
        let options = BARS.get();
        let mut current = wave.get();
        wave_running.set(current.update(options, Bar::Progress, playing.get(), false,
            options.progress == 2 && motion::enabled(1), glib::monotonic_time()));
        wave.set(current);
        draw_progress(widget, cr, w, h, scale.value(), scale.has_visible_focus(), Bar::Progress, Some(current));
        if widget.is_mapped() && (playing.get() || wave_running.get()) && !ticking.replace(true) {
            let (playing, wave_running, ticking, input) =
                (playing.clone(), wave_running.clone(), ticking.clone(), input.clone());
            let previous = Cell::new(glib::monotonic_time());
            widget.add_tick_callback(move |widget, _| {
                let now = glib::monotonic_time();
                let elapsed = (now - previous.replace(now)).clamp(0, 50_000) as f64 / 24_000_000.;
                if widget.is_mapped() && (playing.get() || wave_running.get()) {
                    if playing.get() && let Some(scale) = input.upgrade() {
                        scale.set_value((scale.value() + elapsed) % 1.);
                    }
                    widget.queue_draw();
                    glib::ControlFlow::Continue
                } else {
                    ticking.set(false);
                    glib::ControlFlow::Break
                }
            });
        }
    });
    root
}

pub(super) fn volume_preview(playing: Rc<Cell<bool>>) -> gtk::DrawingArea {
    let canvas = gtk::DrawingArea::new();
    canvas.set_widget_name("preview-volume-progress");
    canvas.add_css_class("theme-painted");
    canvas.set_content_width(180);
    canvas.set_content_height(SLIDER_HEIGHT);
    canvas.set_halign(gtk::Align::Start);
    let wave = Cell::new(WaveMotion {
        amplitude: WaveSpring::new(BARS.get().amplitude),
        ..WaveMotion::new()
    });
    let ticking = Rc::new(Cell::new(false));
    let wave_running = Rc::new(Cell::new(false));
    canvas.set_draw_func(move |widget, cr, w, h| {
        let options = BARS.get();
        let mut current = wave.get();
        let active = options.volume == 2 && playing.get();
        let animate = motion::enabled(1);
        wave_running.set(current.update(options, Bar::Volume, active, false,
            options.volume == 2 && animate, glib::monotonic_time()));
        if active && !animate {
            current.amplitude = WaveSpring::new(options.amplitude);
        }
        wave.set(current);
        draw_progress(widget, cr, w, h, 0.58, false, Bar::Volume, Some(current));
        if wave_running.get() && widget.is_mapped() && !ticking.replace(true) {
            let (wave_running, ticking) = (wave_running.clone(), ticking.clone());
            widget.add_tick_callback(move |widget, _| {
                if wave_running.get() && widget.is_mapped() {
                    widget.queue_draw();
                    glib::ControlFlow::Continue
                } else {
                    ticking.set(false);
                    glib::ControlFlow::Break
                }
            });
        }
    });
    canvas
}

pub(super) fn test_state() -> Value {
    let bars = BARS.get();
    let wave = if bars.progress == 2 { PROGRESS_WAVE.get() } else { VOLUME_WAVE.get() };
    json!({"progress":bars.progress, "volume":bars.volume, "phase":wave.phase,
        "wave_level":wave.amplitude.value / bars.amplitude, "handle_width":wave.handle.value,
        "wave_transition_speed":bars.wave_transition_speed})
}

pub(super) fn is_wavy(bar: Bar) -> bool {
    BARS.get().variant(bar) == 2
}

pub(super) fn fraction(painter: &gtk::DrawingArea, input: &gtk::Scale, x: f64, bar: Bar) -> f64 {
    let point = gtk::graphene::Point::new(x as f32, 0.);
    let x = input
        .compute_point(painter, &point)
        .map_or(x, |point| f64::from(point.x()));
    let inset = if is_wavy(bar) { WAVE_INSET } else { SEEK_INSET };
    ((x - inset) / (painter.width() as f64 - 2. * inset).max(1.)).clamp(0., 1.)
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
    preview_wave: Option<WaveMotion>,
) {
    let options = BARS.get();
    let style = options.variant(bar);
    let width = w as f64;
    let inset = if style == 2 { WAVE_INSET } else { SEEK_INSET };
    if width <= inset * 2. {
        return;
    }
    let ratio = ratio.clamp(0., 1.);
    let end = width - inset;
    let x = inset + (end - inset) * ratio;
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
    if style == 2 {
        let wave = preview_wave.unwrap_or_else(|| match bar {
            Bar::Progress => PROGRESS_WAVE.get(),
            Bar::Volume => VOLUME_WAVE.get(),
        });
        let (amplitude, phase, handle) = (wave.amplitude.value, wave.phase, wave.handle.value);
        let gap = handle / 2. + 4.;
        cr.set_line_width(WAVE_STROKE);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        if x + gap < end {
            tint(inactive);
            cr.move_to(x + gap, y);
            cr.line_to(end, y);
            let _ = cr.stroke();
        }
        let wave_end = x - gap;
        if wave_end > inset {
            let amplitude = match bar {
                Bar::Progress => amplitude,
                Bar::Volume => amplitude * (ratio.min(1. - ratio) / 0.1).min(1.),
            };
            tint(active);
            draw_wave(cr, inset, wave_end, y, amplitude, phase, options.wavelength);
        }
        if focused {
            cr.set_source_rgba(active.red().into(), active.green().into(), active.blue().into(), 0.15);
            let focus_x = x.clamp(7., width.max(14.) - 7.);
            track_segment(cr, focus_x - 7., focus_x + 7., y, h as f64, 6., 6.);
        }
        tint(active);
        track_segment(cr, x - handle / 2., x + handle / 2., y, 18., handle / 2., handle / 2.);
        return;
    }

    let thickness: f64 = match style {
        1 => 4.,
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
        if style == 1 {
            cr.set_line_width(thickness);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            let length = (left_end - track_start - thickness).max(0.);
            cr.move_to(track_start + thickness / 2., y);
            cr.line_to(track_start + thickness / 2. + length, y);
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
    let handle_height = if style == 1 {
        24.
    } else {
        f64::from(h.min(SLIDER_HEIGHT))
    };
    track_segment(cr, x - 2., x + 2., y, handle_height, 2., 2.);
}

fn draw_wave(
    cr: &gtk::cairo::Context, start: f64, end: f64, y: f64, amplitude: f64, phase: f64, wavelength: f64,
) {
    if amplitude < 0.25 {
        cr.move_to(start, y);
        cr.line_to(end, y);
    } else {
        let wave_y = |x: f64| y + amplitude * ((x + phase) * std::f64::consts::TAU / wavelength).sin();
        cr.move_to(start, wave_y(start));
        let mut x = start + 1.5;
        while x < end {
            cr.line_to(x, wave_y(x));
            x += 1.5;
        }
        cr.line_to(end, wave_y(end));
    }
    let _ = cr.stroke();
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
            scale.set_value(fraction(&canvas, &scale, x, Bar::Volume) * scale.adjustment().upper());
        }
    });
    let weak = scale.downgrade();
    let painter = canvas.downgrade();
    drag.connect_drag_update(move |g, dx, _| {
        if let (Some(scale), Some(canvas), Some((start, _))) =
            (weak.upgrade(), painter.upgrade(), g.start_point())
        {
            scale.set_value(fraction(&canvas, &scale, start + dx, Bar::Volume) * scale.adjustment().upper());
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
                None,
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

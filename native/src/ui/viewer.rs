//! Hosts modal readers in the main window and moves the live widget tree when detached.
use super::motion;
use gtk::{gdk, glib, graphene, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

thread_local! {
    static STAGE: glib::WeakRef<gtk::Overlay> = glib::WeakRef::new();
    static INLINE: RefCell<Weak<Reader>> = const { RefCell::new(Weak::new()) };
    static ACTIVATION: RefCell<Option<Activation>> = const { RefCell::new(None) };
}

struct Activation {
    widget: glib::WeakRef<gtk::Widget>,
    point: Option<graphene::Point>,
    time: i64,
    menu_origin: Option<motion::Origin>,
}

impl Activation {
    fn control_origin(&self, stage: &gtk::Overlay) -> Option<motion::Origin> {
        let widget = self.widget.upgrade().filter(gtk::Widget::is_mapped)?;
        let bounds = widget.compute_bounds(stage)?;
        (bounds.width() > 1. && bounds.height() > 1.
            && graphene::Rect::new(0., 0., stage.width() as f32, stage.height() as f32)
                .contains_rect(&bounds)
        ).then(|| motion::Origin::capture(&widget, bounds, super::ripple::corner_radius(&widget) as f32))
    }

    fn origin(&self, stage: &gtk::Overlay) -> Option<motion::Origin> {
        self.menu_origin.clone().or_else(|| self.control_origin(stage))
            .or_else(|| self.point.map(|point| motion::Origin::point(point.x(), point.y())))
    }
}

fn install_activation_capture(stage: &gtk::Overlay) {
    let controller = gtk::EventControllerLegacy::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_stage = stage.downgrade();
    controller.connect_event(move |_, event| {
        let Some(stage) = weak_stage.upgrade() else { return glib::Propagation::Proceed };
        if !stage.root().and_downcast::<gtk::Window>()
            .is_some_and(|window| window.has_css_class("motion-expressive"))
        {
            return glib::Propagation::Proceed;
        }
        let time = glib::monotonic_time();
        let activation = match event.event_type() {
            gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd => {
                event.position().and_then(|(x, y)| {
                    let native = gtk::Native::for_surface(&event.surface()?)?;
                    let (dx, dy) = native.surface_transform();
                    let native = native.dynamic_cast::<gtk::Widget>().ok()?;
                    let point = native.compute_point(&stage, &graphene::Point::new((x + dx) as f32, (y + dy) as f32))?;
                    let picked = native.pick(x + dx, y + dy, gtk::PickFlags::DEFAULT);
                    let widget = picked.and_then(|widget| {
                        if widget.is::<gtk::Button>() {
                            return Some(widget);
                        }
                        widget.ancestor(gtk::Button::static_type())
                            .or_else(|| (widget.width() <= 160 && widget.height() <= 160).then_some(widget))
                    });
                    let mut activation = Activation {
                        widget: widget.as_ref().map_or_else(glib::WeakRef::new, ObjectExt::downgrade),
                        point: Some(point), time, menu_origin: None,
                    };
                    if native.is::<gtk::Popover>() {
                        // Menu callbacks can pop down the native before they create the Reader.
                        activation.menu_origin = activation.control_origin(&stage);
                    }
                    Some(activation)
                })
            }
            gdk::EventType::KeyPress | gdk::EventType::KeyRelease => {
                stage.root().and_downcast::<gtk::Window>()
                    .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
                    .map(|widget| {
                        let mut activation = Activation {
                            widget: widget.downgrade(), point: None, time, menu_origin: None,
                        };
                        if widget.ancestor(gtk::Popover::static_type()).is_some() {
                            activation.menu_origin = activation.control_origin(&stage);
                        }
                        activation
                    })
            }
            _ => return glib::Propagation::Proceed,
        };
        ACTIVATION.with(|pending| pending.replace(activation));
        glib::idle_add_local_once(move || ACTIVATION.with(|pending| {
            if pending.borrow().as_ref().is_some_and(|activation| activation.time == time) {
                pending.take();
            }
        }));
        glib::Propagation::Proceed
    });
    stage.add_controller(controller);
}

pub(super) fn inline_active() -> bool {
    INLINE.with(|active| active.borrow().strong_count() != 0)
}

pub(super) fn close_inline() -> bool {
    let reader = INLINE.with(|active| active.borrow().upgrade());
    if let Some(reader) = reader {
        reader.close();
        true
    } else {
        false
    }
}

pub(super) fn settle_motion(window: &gtk::Window) {
    let reader = INLINE.with(|active| active.borrow().upgrade());
    if let Some(reader) = reader.filter(|reader| {
        reader.parent.upgrade().is_some_and(|parent| parent.upcast_ref::<gtk::Window>() == window)
    }) {
        reader.slide_revision.set(reader.slide_revision.get().wrapping_add(1));
        reader.expand_revision.set(reader.expand_revision.get().wrapping_add(1));
        if reader.closing.get() {
            reader.dismiss_now();
        } else {
            reader.paint_presence(1.);
            reader.paint_extent(if reader.expanded.get() { 1. } else { 0. });
        }
    }
}

pub(super) fn stage(
    application: &impl IsA<gtk::Widget>,
    workspace: &impl IsA<gtk::Widget>,
) -> gtk::Overlay {
    let stage = gtk::Overlay::new();
    stage.set_child(Some(application));
    install_activation_capture(&stage);
    let workspace = workspace.as_ref().downgrade();
    stage.connect_get_child_position(move |stage, child| {
        let reader = INLINE.with(|active| active.borrow().upgrade())?;
        if reader.content.upgrade().as_ref() != Some(child) {
            return None;
        }
        let width = stage.width();
        let height = stage.height();
        let panel_width = reader.size.0.min((width - 32).max(1));
        let panel_height = reader.size.1.min((height - 32).max(1));
        let centered = [(width - panel_width) / 2, (height - panel_height) / 2, panel_width, panel_height];
        let bounds = workspace.upgrade().and_then(|w| w.compute_bounds(stage));
        let result = if let Some(bounds) = bounds.filter(|_| reader.extent.get() > 0.) {
            let outer = [bounds.x(), bounds.y(), bounds.width(), bounds.height()];
            std::array::from_fn(|i| (centered[i] as f32 + (outer[i] - centered[i] as f32) * reader.extent.get()).round() as i32)
        } else {
            centered
        };
        Some(gdk::Rectangle::new(result[0], result[1], result[2], result[3]))
    });
    STAGE.with(|saved| saved.set(Some(&stage)));
    // Keep the window's autoscroll indicator above both the workspace and the reader.
    let window_layer = gtk::Overlay::new();
    window_layer.set_child(Some(&stage));
    window_layer
}

pub(super) fn test_state() -> serde_json::Value {
    let reader = INLINE.with(|active| active.borrow().upgrade());
    let Some(reader) = reader else {
        return serde_json::Value::Null;
    };
    let Some((parent, content)) = reader.parent.upgrade().zip(reader.content.upgrade()) else {
        return serde_json::Value::Null;
    };
    let surface = content.downcast_ref::<motion::Surface>();
    let first_container_paint = surface.and_then(motion::Surface::first_container_paint);
    let rect = |b: graphene::Rect| (b.x(), b.y(), b.width(), b.height());
    serde_json::json!({
        "expanded": reader.expanded.get(),
        "presence": reader.presence.get(),
        "extent": reader.extent.get(),
        "closing": reader.closing.get(),
        "bounds": content.compute_bounds(&parent).map(|b| (b.x(), b.y(), b.width(), b.height())),
        "fullscreen": gtk::prelude::GtkWindowExt::is_fullscreen(&parent),
        "origin": reader.origin.borrow().as_ref().map(|origin| rect(origin.bounds())),
        "painted_container": surface.and_then(motion::Surface::painted_container).map(rect),
        "first_container_bounds": first_container_paint.map(|(_, bounds)| rect(bounds)),
        "activation_to_first_paint_ms": first_container_paint
            .zip(reader.activation.as_ref()).map(|((paint, _), activation)| (paint - activation.time) as f64 / 1000.),
        "open_ms": reader.open_ms.get(),
        "frame_gaps_us": *reader.frame_gaps.borrow(),
    })
}

pub(super) struct Reader {
    parent: glib::WeakRef<gtk::ApplicationWindow>,
    content: glib::WeakRef<gtk::Widget>,
    backdrop: glib::WeakRef<gtk::Widget>,
    detached: glib::WeakRef<gtk::Window>,
    previous_focus: glib::WeakRef<gtk::Widget>,
    activation: Option<Activation>,
    origin: RefCell<Option<motion::Origin>>,
    open_ms: Cell<Option<f64>>,
    frame_gaps: RefCell<Vec<i64>>,
    detach_button: glib::WeakRef<gtk::Button>,
    expand_button: glib::WeakRef<gtk::Button>,
    close_button: glib::WeakRef<gtk::Button>,
    title: String,
    size: (i32, i32),
    expanded: Cell<bool>,
    closing: Cell<bool>,
    presence: Cell<f32>,
    paced_opening: Cell<bool>,
    extent: Cell<f32>,
    slide_revision: Cell<u64>,
    expand_revision: Cell<u64>,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
    on_expand: RefCell<Option<Box<dyn Fn(bool)>>>,
}

impl Reader {
    pub(super) fn new(
        parent: &gtk::ApplicationWindow,
        title: &str,
        size: (i32, i32),
    ) -> Rc<Self> {
        let activation = ACTIVATION.with(RefCell::take)
            .filter(|_| parent.has_css_class("motion-expressive") && motion::enabled(2));
        Rc::new(Self {
            parent: parent.downgrade(),
            content: glib::WeakRef::new(),
            backdrop: glib::WeakRef::new(),
            detached: glib::WeakRef::new(),
            previous_focus: glib::WeakRef::new(),
            origin: RefCell::new(STAGE.with(glib::WeakRef::upgrade)
                .and_then(|stage| activation.as_ref()?.origin(&stage))),
            activation,
            open_ms: Cell::new(None),
            frame_gaps: RefCell::default(),
            detach_button: glib::WeakRef::new(),
            expand_button: glib::WeakRef::new(),
            close_button: glib::WeakRef::new(),
            title: title.into(),
            size,
            expanded: Cell::new(false),
            closing: Cell::new(false),
            presence: Cell::new(1.),
            paced_opening: Cell::new(false),
            extent: Cell::new(0.),
            slide_revision: Cell::new(0),
            expand_revision: Cell::new(0),
            on_close: RefCell::new(None),
            on_expand: RefCell::new(None),
        })
    }

    pub(super) fn controls(self: &Rc<Self>, header: &gtk::Box) -> gtk::Button {
        let expand = super::icon_button("view-fullscreen-symbolic", "Развернуть", "flat");
        expand.set_widget_name("reader-expand");
        let reader = self.clone();
        expand.connect_clicked(move |_| reader.set_expanded(!reader.expanded.get()));
        header.append(&expand);
        self.expand_button.set(Some(&expand));

        let detach = super::icon_button("window-new-symbolic", "В отдельном окне", "flat");
        detach.set_widget_name("reader-detach");
        let reader = self.clone();
        detach.connect_clicked(move |_| reader.detach());
        header.append(&detach);
        self.detach_button.set(Some(&detach));

        let close = super::icon_button("window-close-symbolic", "Закрыть", "flat");
        close.set_widget_name("reader-close");
        let reader = self.clone();
        close.connect_clicked(move |_| reader.close());
        header.append(&close);
        self.close_button.set(Some(&close));
        close
    }

    pub(super) fn panel(
        self: &Rc<Self>,
        body: &impl IsA<gtk::Widget>,
        focus: Option<&gtk::Widget>,
    ) {
        let root = super::vbox(0);
        let header = super::hbox(8);
        header.add_css_class("dialog-bar");
        let title = super::label(&self.title, "section-title");
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        header.append(&title);
        let close = self.controls(&header);
        root.append(&header);
        body.as_ref().set_vexpand(true);
        root.append(body);
        self.mount(&root, focus.unwrap_or_else(|| close.upcast_ref()), || {});
    }

    pub(super) fn mount(
        self: &Rc<Self>,
        body: &impl IsA<gtk::Widget>,
        focus: &impl IsA<gtk::Widget>,
        on_close: impl FnOnce() + 'static,
    ) {
        let Some((parent, stage)) = self.parent.upgrade().zip(STAGE.with(glib::WeakRef::upgrade))
        else {
            on_close();
            return;
        };
        let previous = INLINE.with(|active| active.borrow().upgrade());
        if let Some(previous) = previous {
            previous.dismiss_now();
        }
        self.previous_focus
            .set(gtk::prelude::GtkWindowExt::focus(&parent).as_ref());
        let painted = super::ripple::wrap(body);
        painted.add_css_class("reader-surface");
        painted.set_vexpand(true);
        painted.set_overflow(gtk::Overflow::Hidden);
        let content = motion::surface(&painted);
        content.set_widget_name("reader-surface");
        content.set_accessible_role(gtk::AccessibleRole::Dialog);
        content.update_property(&[
            gtk::accessible::Property::Label(&self.title),
            gtk::accessible::Property::Modal(true),
        ]);
        self.content.set(Some(content.upcast_ref()));
        self.on_close.replace(Some(Box::new(on_close)));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let reader = self.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if reader.expanded.get() {
                reader.set_expanded(false);
            } else {
                reader.close();
            }
            glib::Propagation::Stop
        });
        content.add_controller(keys);
        let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
        backdrop.add_css_class("reader-backdrop");
        backdrop.set_accessible_role(gtk::AccessibleRole::Presentation);
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        let reader = Rc::downgrade(self);
        click.connect_released(move |_, _, _, _| {
            if let Some(reader) = reader.upgrade() {
                reader.close();
            }
        });
        backdrop.add_controller(click);
        self.backdrop.set(Some(backdrop.upcast_ref()));
        INLINE.with(|active| *active.borrow_mut() = Rc::downgrade(self));
        stage.add_overlay(&backdrop);
        stage.add_overlay(&content);
        if self.motion() != 0 {
            self.paint_presence(0.);
            self.animate(false, 1.);
        }
        if let Some(application) = stage.child() {
            application.set_can_target(false);
            application.set_can_focus(false);
        }
        if !focus.grab_focus()
            && let Some(close) = self.close_button.upgrade()
        {
            close.grab_focus();
        }
    }

    fn remove_inline(&self, content: &gtk::Widget) {
        if let Some(stage) = content.parent().and_downcast::<gtk::Overlay>() {
            self.slide_revision.set(self.slide_revision.get().wrapping_add(1));
            self.expand_revision.set(self.expand_revision.get().wrapping_add(1));
            self.extent.set(0.);
            if self.expanded.replace(false) {
                if let Some(painted) = content.first_child() {
                    painted.remove_css_class("reader-expanded");
                }
                if let Some(callback) = self.on_expand.borrow().as_ref() {
                    callback(false);
                }
            }
            stage.remove_overlay(content);
            if let Some(backdrop) = self.backdrop.upgrade() {
                stage.remove_overlay(&backdrop);
            }
            INLINE.with(|active| active.replace(Weak::new()));
            self.release_background(&stage);

        }
    }

    fn release_background(&self, stage: &gtk::Overlay) {
        if let Some(application) = stage.child()
            && !application.can_target()
        {
            application.set_can_target(true);
            application.set_can_focus(true);
            if let Some(focus) = self.previous_focus.upgrade() {
                focus.grab_focus();
            }
        }
    }

    pub(super) fn presentation(&self) -> (bool, bool) {
        (self.detached.upgrade().is_some(), self.expanded.get())
    }

    pub(super) fn restore_presentation(self: &Rc<Self>, detached: bool, expanded: bool) {
        if detached {
            self.detach();
        } else if expanded {
            self.set_expanded(true);
        }
    }

    fn detach(self: &Rc<Self>) {
        let Some((parent, content)) = self.parent.upgrade().zip(self.content.upgrade()) else {
            return;
        };
        if self.detached.upgrade().is_some() {
            return;
        }
        let detached = gtk::Window::builder()
            .title(&self.title)
            .default_width(self.size.0)
            .default_height(self.size.1)
            .build();
        detached.set_application(parent.application().as_ref());
        let focused = gtk::prelude::GtkWindowExt::focus(&parent).filter(|focus| {
            focus == &content || focus.is_ancestor(&content)
        });
        self.remove_inline(&content);
        for control in [&self.detach_button, &self.expand_button] {
            if let Some(button) = control.upgrade() {
                button.set_visible(false);
            }
        }
        self.paint_presence(1.);
        if let Some(painted) = content.first_child() {
            painted.add_css_class("reader-detached");
        }
        content.update_property(&[gtk::accessible::Property::Modal(false)]);
        detached.set_child(Some(&content));
        self.detached.set(Some(&detached));
        super::autoscroll::install(&detached);
        let reader = Rc::downgrade(self);
        detached.connect_close_request(move |_| {
            if let Some(reader) = reader.upgrade() {
                reader.finish();
            }
            glib::Propagation::Proceed
        });
        detached.present();
        if !focused.is_some_and(|widget| widget.is_visible() && widget.grab_focus())
            && let Some(close) = self.close_button.upgrade()
        {
            close.grab_focus();
        }
    }

    pub(super) fn close(self: &Rc<Self>) {
        if let Some(detached) = self.detached.upgrade() {
            detached.close();
        } else if !self.closing.replace(true) {
            self.expand_revision.set(self.expand_revision.get().wrapping_add(1));
            if let Some(content) = self.content.upgrade() {
                content.set_can_target(false);
                if let Some(backdrop) = self.backdrop.upgrade() {
                    backdrop.set_can_target(false);
                }
                if let Some(stage) = content.parent().and_downcast::<gtk::Overlay>() {
                    if self.presence.get() == 1. && self.motion() == 2 {
                        self.origin.replace(self.activation.as_ref()
                            .and_then(|activation| activation.control_origin(&stage)));
                    }
                    self.release_background(&stage);
                }
            }
            self.animate(false, 0.);
        }
    }

    fn dismiss_now(&self) {
        if let Some(content) = self.content.upgrade() {
            self.remove_inline(&content);
        }
        self.finish();
    }

    pub(super) fn motion(&self) -> u32 {
        if !motion::enabled(1) {
            return 0;
        }
        if self.parent.upgrade().is_some_and(|window| window.has_css_class("motion-expressive")) {
            2
        } else {
            1
        }
    }

    fn paint_presence(&self, value: f32) {
        self.presence.set(value);
        let mode = self.motion();
        if let Some(content) = self.content.upgrade().and_downcast::<motion::Surface>() {
            let origin = (mode == 2 && value < 1.).then(|| self.origin.borrow().clone()).flatten();
            if let Some(origin) = origin {
                let radius = if self.extent.get() >= 1. { 0. } else { 24. };
                content.set_container(Some((origin, value, radius)));
                content.set_opacity(1.);
                content.set_pose(1., 0.);
            } else {
                content.set_container(None);
                content.set_opacity(f64::from(value.clamp(0., 1.)));
                let (scale, offset) = if mode == 1 { (0.06, 18.) } else { (0.04, 12.) };
                content.set_pose(1. - scale * (1. - value), offset * (1. - value));
            }
        }
        if let Some(backdrop) = self.backdrop.upgrade() {
            backdrop.set_opacity(if mode == 1 { f64::from(value.clamp(0., 1.)) } else { 1. });
        }
    }

    fn paint_extent(&self, value: f32) {
        self.extent.set(value);
        if let Some(content) = self.content.upgrade() {
            if let Some(surface) = content.first_child() {
                if value >= 1. {
                    surface.add_css_class("reader-expanded");
                } else {
                    surface.remove_css_class("reader-expanded");
                }
            }
            if let Some(stage) = content.parent() {
                stage.queue_allocate();
            }
        }
    }

    pub(super) fn pace_opening(&self) {
        self.paced_opening.set(true);
    }

    fn animate(self: &Rc<Self>, resize: bool, target: f32) {
        let (revision, current) = if resize {
            (&self.expand_revision, &self.extent)
        } else {
            (&self.slide_revision, &self.presence)
        };
        let token = revision.get().wrapping_add(1);
        revision.set(token);
        let from = current.get();
        let mode = self.motion();
        let Some(content) = self.content.upgrade() else { return };
        let set = move |reader: &Reader, value| {
            if resize { reader.paint_extent(value) } else { reader.paint_presence(value) }
        };
        if mode == 0 || !content.is_mapped() || (from - target).abs() < f32::EPSILON {
            set(self, target);
            if !resize && target == 0. { self.dismiss_now(); }
            return;
        }
        let container = !resize && mode == 2 && self.origin.borrow().is_some();
        let duration = match (mode, resize, target == 0.) {
            (2, true, _) => 340_000.,
            (2, false, true) if container => 170_000.,
            (2, false, false) if container => 240_000.,
            (2, false, true) => 225_000.,
            (2, false, false) => 260_000.,
            (_, true, _) => 300_000.,
            (_, false, true) => 190_000.,
            (_, false, false) => 270_000.,
        };
        let duration = if container { duration * (from - target).abs().max(0.25) } else { duration };
        let started = glib::monotonic_time();
        let first_frame = Cell::new(None);
        let last_frame = Cell::new(None);
        let opening = !resize && target == 1.;
        let paced_opening = opening && self.paced_opening.get();
        let opening_elapsed = Cell::new(0);
        let measure = crate::config::test() && opening;
        let reader = self.clone();
        content.add_tick_callback(move |_, clock| {
            let frame = clock.frame_time();
            let start = if mode == 1 { started } else { first_frame.get().unwrap_or(frame) };
            first_frame.set(Some(start));
            let current_token = if resize { reader.expand_revision.get() } else { reader.slide_revision.get() };
            if current_token != token { return glib::ControlFlow::Break; }
            let gap = last_frame.replace(Some(frame)).map_or(0, |last| frame - last);
            if measure && gap > 0 {
                reader.frame_gaps.borrow_mut().push(gap);
            }
            // Advance from presented frames so opening does not jump after delayed layout.
            let elapsed = if paced_opening {
                let elapsed = opening_elapsed.get() + gap.clamp(0, 25_000);
                opening_elapsed.set(elapsed);
                elapsed
            } else {
                frame - start
            };
            let t = if reader.motion() == 0 { 1. }
                else { (elapsed as f32 / duration).clamp(0., 1.) };
            let curve = if !resize && target == 0. { t * t }
                else { motion::ease_out(t) };
            set(&reader, from + (target - from) * curve);
            if t >= 1. {
                if !resize && target == 1. {
                    reader.open_ms.set(Some((frame - reader.activation.as_ref()
                        .map_or(started, |activation| activation.time)) as f64 / 1000.));
                }
                if !resize && target == 0. { reader.dismiss_now(); }
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn finish(&self) {
        if let Some(on_close) = self.on_close.take() {
            on_close();
        }
    }

    pub(super) fn connect_expand(&self, callback: impl Fn(bool) + 'static) {
        self.on_expand.replace(Some(Box::new(callback)));
    }

    fn set_expanded(self: &Rc<Self>, expanded: bool) {
        if self.closing.get() || self.expanded.replace(expanded) == expanded {
            return;
        }
        self.animate(true, if expanded { 1. } else { 0. });
        if let Some(button) = self.expand_button.upgrade() {
            let (icon, label) = if expanded {
                ("view-restore-symbolic", "Восстановить размер")
            } else {
                ("view-fullscreen-symbolic", "Развернуть")
            };
            super::set_md_icon(&button, icon);
            super::set_action_label(&button, label);
        }
        if let Some(callback) = self.on_expand.borrow().as_ref() {
            callback(expanded);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.finish();
    }
}

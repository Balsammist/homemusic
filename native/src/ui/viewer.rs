//! Hosts modal readers in the main window and moves the live widget tree when detached.
use super::motion;
use gtk::{gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

thread_local! {
    static STAGE: glib::WeakRef<gtk::Overlay> = glib::WeakRef::new();
    static INLINE: RefCell<Weak<Reader>> = const { RefCell::new(Weak::new()) };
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

pub(super) fn stage(
    application: &impl IsA<gtk::Widget>,
    workspace: &impl IsA<gtk::Widget>,
) -> gtk::Overlay {
    let stage = gtk::Overlay::new();
    stage.set_child(Some(application));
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
    serde_json::json!({
        "expanded": reader.expanded.get(),
        "presence": reader.presence.get(),
        "extent": reader.extent.get(),
        "closing": reader.closing.get(),
        "bounds": content.compute_bounds(&parent).map(|b| (b.x(), b.y(), b.width(), b.height())),
        "fullscreen": gtk::prelude::GtkWindowExt::is_fullscreen(&parent),
    })
}

pub(super) struct Reader {
    parent: glib::WeakRef<gtk::ApplicationWindow>,
    content: glib::WeakRef<gtk::Widget>,
    backdrop: glib::WeakRef<gtk::Widget>,
    detached: glib::WeakRef<gtk::Window>,
    previous_focus: glib::WeakRef<gtk::Widget>,
    detach_button: glib::WeakRef<gtk::Button>,
    expand_button: glib::WeakRef<gtk::Button>,
    close_button: glib::WeakRef<gtk::Button>,
    title: String,
    size: (i32, i32),
    expanded: Cell<bool>,
    closing: Cell<bool>,
    presence: Cell<f32>,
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
        Rc::new(Self {
            parent: parent.downgrade(),
            content: glib::WeakRef::new(),
            backdrop: glib::WeakRef::new(),
            detached: glib::WeakRef::new(),
            previous_focus: glib::WeakRef::new(),
            detach_button: glib::WeakRef::new(),
            expand_button: glib::WeakRef::new(),
            close_button: glib::WeakRef::new(),
            title: title.into(),
            size,
            expanded: Cell::new(false),
            closing: Cell::new(false),
            presence: Cell::new(1.),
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
        content.set_overflow(gtk::Overflow::Visible);
        content.set_overflow(gtk::Overflow::Hidden);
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
            if let Some(application) = stage.child() {
                application.set_can_target(true);
                application.set_can_focus(true);
            }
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
            self.animate(false, 0.);
        }
    }

    fn dismiss_now(&self) {
        if let Some(content) = self.content.upgrade() {
            self.remove_inline(&content);
        }
        self.finish();
    }

    fn motion(&self) -> u32 {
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
        if let Some(content) = self.content.upgrade().and_downcast::<motion::Surface>() {
            content.set_opacity(f64::from(value.clamp(0., 1.)));
            content.set_pose(0.94 + 0.06 * value, 18. * (1. - value));
        }
        if let Some(backdrop) = self.backdrop.upgrade() {
            backdrop.set_opacity(f64::from(value.clamp(0., 1.)));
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
        let duration = match (mode, resize, target == 0.) {
            (2, true, _) => 340_000.,
            (2, false, true) => 225_000.,
            (2, false, false) => 320_000.,
            (_, true, _) => 300_000.,
            (_, false, true) => 190_000.,
            (_, false, false) => 270_000.,
        };
        let time = glib::monotonic_time();
        let reader = self.clone();
        content.add_tick_callback(move |_, clock| {
            let current_token = if resize { reader.expand_revision.get() } else { reader.slide_revision.get() };
            if current_token != token { return glib::ControlFlow::Break; }
            let t = if reader.motion() == 0 { 1. }
                else { ((clock.frame_time() - time) as f32 / duration).clamp(0., 1.) };
            let curve = if !resize && target == 0. { t * t }
                else { 1. - (1. - t).powi(3) };
            set(&reader, from + (target - from) * curve);
            if t >= 1. {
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

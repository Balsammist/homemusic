//! Hosts modal readers in the main window and moves the live widget tree when detached.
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
        if reader.expanded.get()
            && let Some(bounds) = workspace.upgrade().and_then(|w| w.compute_bounds(stage))
        {
            return Some(gdk::Rectangle::new(
                bounds.x().round() as i32,
                bounds.y().round() as i32,
                bounds.width().round() as i32,
                bounds.height().round() as i32,
            ));
        }
        let width = stage.width();
        let height = stage.height();
        let panel_width = reader.size.0.min((width - 32).max(1));
        let panel_height = reader.size.1.min((height - 32).max(1));
        Some(gdk::Rectangle::new(
            (width - panel_width) / 2,
            (height - panel_height) / 2,
            panel_width,
            panel_height,
        ))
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
        close_inline();
        self.previous_focus
            .set(gtk::prelude::GtkWindowExt::focus(&parent).as_ref());
        let content = super::ripple::wrap(body);
        content.set_widget_name("reader-surface");
        content.add_css_class("reader-surface");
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
            self.set_expanded(false);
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
        content.add_css_class("reader-detached");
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

    pub(super) fn close(&self) {
        if let Some(detached) = self.detached.upgrade() {
            detached.close();
        } else if let Some(content) = self.content.upgrade() {
            self.remove_inline(&content);
            self.finish();
        }
    }

    fn finish(&self) {
        if let Some(on_close) = self.on_close.take() {
            on_close();
        }
    }

    pub(super) fn connect_expand(&self, callback: impl Fn(bool) + 'static) {
        self.on_expand.replace(Some(Box::new(callback)));
    }

    fn set_expanded(&self, expanded: bool) {
        if self.expanded.replace(expanded) == expanded {
            return;
        }
        if let Some(content) = self.content.upgrade() {
            if expanded {
                content.add_css_class("reader-expanded");
            } else {
                content.remove_css_class("reader-expanded");
            }
            if let Some(stage) = content.parent() {
                stage.queue_allocate();
            }
        }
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

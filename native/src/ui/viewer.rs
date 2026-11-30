//! Hosts readers in the main window, and moves the live widget tree when detached.
use gtk::{gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

thread_local! {
    static STAGE: glib::WeakRef<gtk::Stack> = glib::WeakRef::new();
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

pub(super) fn stage(body: &impl IsA<gtk::Widget>) -> gtk::Stack {
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.add_named(body, Some("workspace"));
    STAGE.with(|stage| stage.set(Some(&stack)));
    stack
}

pub(super) struct Reader {
    parent: glib::WeakRef<gtk::ApplicationWindow>,
    content: glib::WeakRef<gtk::Widget>,
    detached: glib::WeakRef<gtk::Window>,
    previous_focus: glib::WeakRef<gtk::Widget>,
    title: String,
    size: (i32, i32),
    fullscreen_requested: Cell<bool>,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
    on_fullscreen: RefCell<Option<Box<dyn Fn(bool)>>>,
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
            detached: glib::WeakRef::new(),
            previous_focus: glib::WeakRef::new(),
            title: title.into(),
            size,
            fullscreen_requested: Cell::new(false),
            on_close: RefCell::new(None),
            on_fullscreen: RefCell::new(None),
        })
    }

    pub(super) fn controls(self: &Rc<Self>, header: &gtk::Box) -> gtk::Button {
        let detach = super::button("В отдельном окне", None, "flat");
        detach.set_widget_name("reader-detach");
        let reader = self.clone();
        detach.connect_clicked(move |button| {
            if reader.detach() {
                button.set_visible(false);
            }
        });
        header.append(&detach);
        let close = super::icon_button("window-close-symbolic", "Закрыть", "flat");
        close.set_widget_name("reader-close");
        let reader = self.clone();
        close.connect_clicked(move |_| reader.close());
        header.append(&close);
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
            previous.close();
        }
        self.previous_focus
            .set(gtk::prelude::GtkWindowExt::focus(&parent).as_ref());
        let content = super::ripple::wrap(body);
        self.content.set(Some(content.upcast_ref()));
        self.on_close.replace(Some(Box::new(on_close)));
        let keys = gtk::EventControllerKey::new();
        let reader = self.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if reader.fullscreen_requested.get() {
                reader.toggle_fullscreen();
            } else {
                reader.close();
            }
            glib::Propagation::Stop
        });
        content.add_controller(keys);
        stage.add_child(&content);
        stage.set_visible_child(&content);
        INLINE.with(|active| *active.borrow_mut() = Rc::downgrade(self));
        focus.grab_focus();
    }

    fn remove_inline(&self, content: &gtk::Widget) {
        if let Some(stage) = content.parent().and_downcast::<gtk::Stack>() {
            stage.set_visible_child_name("workspace");
            stage.remove(content);
            INLINE.with(|active| active.replace(Weak::new()));
            if self.fullscreen_requested.replace(false)
                && let Some(parent) = self.parent.upgrade()
            {
                parent.unfullscreen();
                self.fullscreen_changed(false);
            }
            if let Some(focus) = self.previous_focus.upgrade() {
                focus.grab_focus();
            }
        }
    }

    fn detach(self: &Rc<Self>) -> bool {
        let Some((parent, content)) = self.parent.upgrade().zip(self.content.upgrade()) else {
            return false;
        };
        if self.detached.upgrade().is_some() {
            return false;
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
        if let Some(focused) = focused {
            focused.grab_focus();
        }
        true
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

    pub(super) fn connect_fullscreen(&self, callback: impl Fn(bool) + 'static) {
        self.on_fullscreen.replace(Some(Box::new(callback)));
    }

    fn fullscreen_changed(&self, active: bool) {
        if let Some(callback) = self.on_fullscreen.borrow().as_ref() {
            callback(active);
        }
    }

    pub(super) fn toggle_fullscreen(&self) {
        let window = self
            .detached
            .upgrade()
            .or_else(|| self.parent.upgrade().map(gtk::ApplicationWindow::upcast));
        if let Some(window) = window {
            let active = !self.fullscreen_requested.get() && !window.is_fullscreen();
            self.fullscreen_requested.set(active);
            if active {
                window.fullscreen();
            } else {
                window.unfullscreen();
            }
            self.fullscreen_changed(active);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.finish();
    }
}

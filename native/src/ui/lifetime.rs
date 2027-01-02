//! The application owns one Ui until its main window is removed. Hiding to
//! the tray keeps the same subscriptions and playback session.
use super::*;

pub(super) fn install(
    app: &gtk::Application,
    ui: &Rc<Ui>,
    rx: async_channel::Receiver<Event>,
    previous: &gtk::Button,
    next: &gtk::Button,
    present: bool,
) {
    *ui.mpris.borrow_mut() = mpris::install(ui);
    let tray = tray::install(app, ui, previous, next, present);
    let weak = Rc::downgrade(ui);
    ui.window.connect_close_request(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.finish_playback();
        }
        glib::Propagation::Proceed
    });
    let weak = Rc::downgrade(ui);
    let events = glib::spawn_future_local(async move {
        while let Ok(event) = rx.recv().await {
            let Some(ui) = weak.upgrade() else { break };
            ui.handle(event);
        }
    });
    {
        let weak = Rc::downgrade(ui);
        search::bind_link(&ui.status, move || {
            if let Some(u) = weak.upgrade() {
                u.navigate("download_jobs", true);
            }
        });
        let weak = Rc::downgrade(ui);
        ui.window.connect_map(move |_| {
            if let Some(u) = weak.upgrade() {
                u.schedule_notice_expiry();
            }
        });
        let pending = ui.status_timeout.clone();
        ui.window.connect_unmap(move |_| {
            if let Some(timeout) = pending.borrow_mut().take() {
                timeout.remove();
            }
        });
    }
    let animations = gtk::Settings::default().map(|settings| {
        let weak = Rc::downgrade(ui);
        let id = settings.connect_gtk_enable_animations_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.apply_transport_motion(&read_pref("transport_motion"));
            }
        });
        (settings, id)
    });
    let offers = {
        let ui = Rc::downgrade(ui);
        glib::timeout_add_seconds_local(6, move || {
            let Some(ui) = ui.upgrade() else {
                return glib::ControlFlow::Break;
            };
            ui.flush_offers();
            glib::ControlFlow::Continue
        })
    };
    let tick = {
        let u = Rc::downgrade(ui);
        glib::timeout_add_local(Duration::from_millis(500), move || {
            if let Some(u) = u.upgrade() {
                u.tick();
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        })
    };
    ui.install_shortcuts(&ui.window);

    let weak = Rc::downgrade(ui);
    let shortcuts = app.connect_window_added(move |_, window| {
        if let Some(ui) = weak.upgrade()
            && window != ui.window.upcast_ref::<gtk::Window>()
        {
            ui.install_shortcuts(window);
        }
    });

    let ui = ui.clone();
    let cleanup = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
    let registration = cleanup.clone();
    let resources = RefCell::new(Some((tick, offers, shortcuts, animations, tray)));
    let removed = app.connect_window_removed(move |app, window| {
        if window != ui.window.upcast_ref::<gtk::Window>() {
            return;
        }
        if let Some((tick, offers, shortcuts, animations, tray)) = resources.take() {
            if let Some(id) = cleanup.take() {
                app.disconnect(id);
            }
            app.disconnect(shortcuts);
            app.remove_action("quit");
            ui.tx.close();
            events.abort();
            tick.remove();
            offers.remove();
            if let Some((settings, id)) = animations {
                settings.disconnect(id);
            }
            if let Some(cleanup) = tray {
                cleanup();
            }
            ui.mpris.take();
        }
    });
    registration.replace(Some(removed));
}

#[test]
#[ignore = "requires isolated GTK display, session bus and test profile"]
fn reopen_window() {
    assert!(crate::config::test());
    gtk::init().unwrap();
    let app = gtk::Application::new(
        Some("io.github.balsammist.Reopen"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE).unwrap();
    for _ in 0..3 {
        let ui = create_window(&app, true).unwrap();
        let weak = Rc::downgrade(&ui);
        build(&app, true);
        assert_eq!(app.windows().len(), 1);
        assert!(ui.mpris.borrow().is_some());
        ui.repeat_button.emit_clicked();
        assert_eq!(ui.repeat.get(), 1);
        ui.fill_sidebar(&json!([{"id":"fixture","name":"Fixture"}]));
        // A queued reply may outlive both its route and its selected source.
        let old_page = ui.page.request();
        ui.page.navigate("likes");
        ui.page.request();
        ui.status_loader.set_visible(true);
        ui.handle(Event::Page(old_page, "home".into(), Err("stale".into())));
        assert!(ui.status_loader.get_visible());
        assert_eq!(ui.page.route().as_str(), "likes");
        ui.resolving_pause.set(Some(true));
        ui.restore_position.set(Some(42.));
        ui.handle(Event::Resolved(
            ui.resolve.get().wrapping_sub(1),
            Err("stale".into()),
        ));
        assert_eq!(ui.resolving_pause.get(), Some(true));
        assert_eq!(ui.restore_position.get(), Some(42.));
        let window = ui.window.downgrade();
        let provider = ui.theme.provider.downgrade();
        ui.window.destroy();
        drop(ui);
        let context = glib::MainContext::default();
        for _ in 0..100 {
            if !context.iteration(false) {
                break;
            }
        }
        assert_eq!(weak.strong_count(), 0);
        assert!(window.upgrade().is_none());
        assert!(provider.upgrade().is_none());
        assert!(!app.has_action("quit"));
    }
}

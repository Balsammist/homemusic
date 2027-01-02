//! One set of history and route controls per window.
use super::*;
pub(super) fn bind(
    ui: &Rc<Ui>,
    back: gtk::Button,
    forward: gtk::Button,
    home: gtk::Button,
    create: gtk::Button,
    downloads_jobs: gtk::Button,
    preferences: gtk::Button,
) {
    {
        let weak_u = Rc::downgrade(ui);
        swipe::install(ui);
        back.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.history_step(-1)
        });
    }
    {
        let weak_u = Rc::downgrade(ui);
        forward.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.history_step(1)
        });
    }
    {
        let weak_u = Rc::downgrade(ui);
        home.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.navigate("home", false)
        });
    }
    {
        let weak_u = Rc::downgrade(ui);
        create.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.create_playlist()
        });
    }
    {
        let weak = Rc::downgrade(ui);
        downloads_jobs.connect_clicked(move |source| {
            if let Some(u) = weak.upgrade() {
                let route = if u.page.route().as_str() == "downloads" {
                    "download_jobs"
                } else {
                    "downloads"
                };
                u.navigate_from_widget(route, source);
            }
        });
    }
    {
        let weak_u = Rc::downgrade(ui);
        preferences.connect_clicked(move |source| {
            let Some(u) = weak_u.upgrade() else { return };
            if u.page.route().as_str() == "settings" {
                if u.history_index.get() == 0 {
                    u.navigate("home", false);
                } else {
                    u.history_step(-1);
                }
            } else {
                u.navigate_from_widget("settings", source);
            }
        });
    }

    for (b, key) in &ui.nav_buttons {
        let key = key.clone();
        let weak_u = Rc::downgrade(ui);
        b.connect_toggled(move |b| {
            let Some(u) = weak_u.upgrade() else { return };
            if b.is_active() && !u.switching_nav.get() {
                u.navigate_from_widget(&key, b);
            }
        });
    }
    // Reserve only the two navigation buttons; do not compete with primary drags.
    for (button, direction) in [(8, -1), (9, 1)] {
        let mouse = gtk::GestureClick::new();
        mouse.set_button(button);
        mouse.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(ui);
        mouse.connect_pressed(move |_, _, _, _| {
            if let Some(u) = weak.upgrade() {
                u.history_step(direction);
            }
        });
        ui.window.add_controller(mouse);
    }
}

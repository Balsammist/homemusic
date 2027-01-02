//! StatusNotifierItem for the desktop tray, using GTK's session bus connection.
use gtk::{gdk_pixbuf::Pixbuf, gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierItem";
const XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
 <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
 <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
 <property name="Menu" type="o" access="read"/>
 <property name="Category" type="s" access="read"/>
 <property name="Id" type="s" access="read"/>
 <property name="Title" type="s" access="read"/>
 <property name="Status" type="s" access="read"/>
 <property name="WindowId" type="i" access="read"/>
 <property name="IconName" type="s" access="read"/>
 <property name="IconPixmap" type="a(iiay)" access="read"/>
 <property name="ItemIsMenu" type="b" access="read"/>
</interface></node>"#;

const MENU: &str = "/Menu";
const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
 <method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
 <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
 <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
 <property name="Version" type="u" access="read"/>
</interface></node>"#;
const LABELS: [&str; 6] = [
    "Показать HomeMusic",
    "Свернуть в трей",
    "Предыдущий трек",
    "Воспроизвести / пауза",
    "Следующий трек",
    "Выйти",
];

fn layout() -> glib::Variant {
    use std::collections::HashMap;
    let children = LABELS
        .iter()
        .enumerate()
        .map(|(i, label)| {
            (
                i as i32 + 1,
                HashMap::from([("label", label.to_variant())]),
                Vec::<glib::Variant>::new(),
            )
                .to_variant()
        })
        .collect::<Vec<_>>();
    (
        1u32,
        (
            0i32,
            HashMap::from([("children-display", "submenu".to_variant())]),
            children,
        ),
    )
        .to_variant()
}

struct Tray {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    ready: Cell<bool>,
    generation: Cell<u64>,
}
impl Tray {
    fn show(&self) {
        if let Some(w) = self.window.upgrade() {
            w.unminimize();
            w.present();
        }
    }
    fn hide(&self) {
        if self.ready.get()
            && let Some(w) = self.window.upgrade()
        {
            w.set_visible(false);
        }
    }
    fn set_ready(&self, ready: bool) {
        self.ready.set(ready);
        if !ready && self.window.upgrade().is_some_and(|w| !w.is_visible()) {
            self.show();
        }
    }
    fn invalidate(&self) {
        self.generation.set(self.generation.get() + 1);
        self.set_ready(false);
    }
    fn register(self: &Rc<Self>, bus: gio::DBusConnection, owner: String) {
        let tray = self.clone();
        let id = self.generation.get() + 1;
        self.generation.set(id);
        glib::spawn_future_local(async move {
            let path = "/StatusNotifierWatcher";
            let flags = gio::DBusCallFlags::NO_AUTO_START;
            let registered = bus
                .call_future(
                    Some(&owner),
                    path,
                    WATCHER,
                    "RegisterStatusNotifierItem",
                    Some(&(PATH,).to_variant()),
                    None,
                    flags,
                    2000,
                )
                .await;
            if tray.generation.get() != id {
                return;
            }
            let ready = registered.is_ok()
                && bus
                    .call_future(
                        Some(&owner),
                        path,
                        "org.freedesktop.DBus.Properties",
                        "Get",
                        Some(&(WATCHER, "IsStatusNotifierHostRegistered").to_variant()),
                        None,
                        flags,
                        2000,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.get::<(glib::Variant,)>())
                    .and_then(|(v,)| v.get::<bool>())
                    .unwrap_or(false);
            if tray.generation.get() == id {
                tray.set_ready(ready);
            }
        });
    }
}

pub(super) fn install(
    app: &gtk::Application,
    ui: &Rc<super::Ui>,
    previous: &gtk::Button,
    next: &gtk::Button,
    present: bool,
) {
    let tray = Rc::new(Tray {
        window: ui.window.downgrade(),
        ready: Cell::new(false),
        generation: Cell::new(0),
    });
    let t = tray.clone();
    // Intercept compositor close before playback teardown.
    ui.window.connect_close_request(move |_| {
        if t.ready.get() {
            t.hide();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    let action = gio::SimpleAction::new("quit", None);
    let weak = Rc::downgrade(ui);
    action.connect_activate(move |_, _| {
        if let Some(u) = weak.upgrade() {
            u.quit();
        }
    });
    app.add_action(&action);
    if !present {
        let t = tray.clone();
        glib::timeout_add_seconds_local_once(5, move || {
            if !t.ready.get() {
                t.show()
            }
        });
    }
    let Some(connection) = app.dbus_connection() else {
        tray.set_ready(false);
        return;
    };
    let interface = |xml, name| {
        gio::DBusNodeInfo::for_xml(xml)
            .unwrap()
            .lookup_interface(name)
            .unwrap()
    };
    let weak = Rc::downgrade(ui);
    let t = tray.clone();
    let controls = [
        previous.downgrade(),
        ui.play_button.downgrade(),
        next.downgrade(),
    ];
    let menu = connection
        .register_object(MENU, &interface(MENU_XML, "com.canonical.dbusmenu"))
        .property(|_, _, _, _, _| 4u32.to_variant())
        .method_call(move |_, _, _, _, method, args, call| match method {
            "GetLayout" => call.return_value(Some(&layout())),
            "AboutToShow" => call.return_value(Some(&(false,).to_variant())),
            _ => {
                call.return_value(None);
                if args.child_get::<String>(1) == "clicked" {
                    match args.child_get::<i32>(0) {
                        1 => t.show(),
                        2 => t.hide(),
                        id @ 3..=5 => {
                            if let Some(b) = controls[id as usize - 3]
                                .upgrade()
                                .filter(|b| b.is_sensitive())
                            {
                                b.emit_clicked()
                            }
                        }
                        6 => {
                            if let Some(u) = weak.upgrade() {
                                u.quit()
                            }
                        }
                        _ => (),
                    }
                }
            }
        })
        .build();
    let Ok(menu) = menu else {
        tray.set_ready(false);
        return;
    };
    let t = tray.clone();
    let play = ui.play_button.downgrade();
    let pixmaps = icon_pixmaps();
    let icon_name = if pixmaps.is_empty() {
        "audio-x-generic"
    } else {
        ""
    };
    let pixmaps = pixmaps.to_variant();
    let object = connection
        .register_object(PATH, &interface(XML, "org.kde.StatusNotifierItem"))
        .method_call(move |_, _, _, _, method, _, call| {
            call.return_value(None);
            if method == "SecondaryActivate" {
                if let Some(b) = play.upgrade().filter(|b| b.is_sensitive()) {
                    b.emit_clicked();
                }
            } else if t.ready.get()
                && t.window
                    .upgrade()
                    .is_some_and(|w| w.is_active() && w.is_visible())
            {
                t.hide()
            } else {
                t.show()
            }
        })
        .property(move |_, _, _, _, property| match property {
            "Menu" => glib::variant::ObjectPath::try_from(MENU)
                .unwrap()
                .to_variant(),
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => "homemusic-native".to_variant(),
            "Title" => "HomeMusic".to_variant(),
            "Status" => "Active".to_variant(),
            "WindowId" => 0i32.to_variant(),
            "IconName" => icon_name.to_variant(),
            "IconPixmap" => pixmaps.clone(),
            "ItemIsMenu" => false.to_variant(),
            _ => unreachable!(),
        })
        .build();
    let Ok(object) = object else {
        let _ = connection.unregister_object(menu);
        tray.set_ready(false);
        return;
    };
    let t = tray.clone();
    let signals = connection.subscribe_to_signal(
        Some(WATCHER),
        Some(WATCHER),
        None,
        Some("/StatusNotifierWatcher"),
        None,
        gio::DBusSignalFlags::NONE,
        move |s| match s.signal_name {
            "StatusNotifierHostRegistered" => {
                t.register(s.connection.clone(), s.sender_name.into())
            }
            "StatusNotifierHostUnregistered" => t.invalidate(),
            _ => (),
        },
    );
    let t = tray.clone();
    let watcher = gio::bus_watch_name_on_connection(
        &connection,
        WATCHER,
        gio::BusNameWatcherFlags::NONE,
        move |bus, _, owner| t.register(bus, owner.into()),
        move |_, _| tray.invalidate(),
    );
    let registrations = RefCell::new(Some((watcher, signals, object, menu)));
    app.connect_shutdown(move |_| {
        if let Some((watcher, _signals, object, menu)) = registrations.take() {
            gio::bus_unwatch_name(watcher);
            let _ = connection.unregister_object(object);
            let _ = connection.unregister_object(menu);
        }
    });
}

fn icon_pixmaps() -> Vec<(i32, i32, Vec<u8>)> {
    let asset = glib::Bytes::from_static(include_bytes!("../../assets/homemusic.svg"));
    let stream = gio::MemoryInputStream::from_bytes(&asset);
    let Ok(icon) = Pixbuf::from_stream_at_scale(&stream, 32, 32, true, gio::Cancellable::NONE)
    else {
        return Vec::new();
    };
    let (width, height, stride, channels) = (
        icon.width(),
        icon.height(),
        icon.rowstride(),
        icon.n_channels(),
    );
    let rgba = icon.read_pixel_bytes();
    let mut argb = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        let start = (row * stride) as usize;
        let end = start + (width * channels) as usize;
        for pixel in rgba[start..end].chunks_exact(channels as usize) {
            // StatusNotifierItem uses network-order ARGB32, while GdkPixbuf uses RGBA.
            argb.extend_from_slice(&[
                pixel.get(3).copied().unwrap_or(255),
                pixel[0],
                pixel[1],
                pixel[2],
            ]);
        }
    }
    vec![(width, height, argb)]
}

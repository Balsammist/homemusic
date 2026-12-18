use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use std::cell::RefCell;

const EXPAND_US: i64 = 280_000;
const FADE_AFTER_US: i64 = 110_000;
const FINISH_US: i64 = 340_000;

thread_local! {
    static SOURCE: RefCell<Option<(glib::WeakRef<gtk::Widget>, i64)>> = const { RefCell::new(None) };
    static TEST_PRESS: RefCell<serde_json::Value> = const { RefCell::new(serde_json::Value::Null) };
}

pub(super) fn test_press() -> serde_json::Value {
    TEST_PRESS.with(|press| press.borrow().clone())
}

struct Ripple {
    bounds: graphene::Rect,
    point: graphene::Point,
    clip: graphene::Rect,
    color: gdk::RGBA,
    corners: f64,
    started: i64,
    test: bool,
}

pub(super) fn dropdown(options: &[&str]) -> gtk::DropDown {
    let control = gtk::DropDown::from_strings(options);
    // The list opens in its own native surface, outside the window's paint layer.
    let popover = std::iter::successors(control.first_child(), |child| child.next_sibling())
        .find_map(|child| child.downcast::<gtk::Popover>().ok());
    if let Some(popover) = popover
        && let Some(content) = popover.child()
    {
        popover.set_child(gtk::Widget::NONE);
        popover.set_child(Some(&wrap(&content)));
    }
    control
}

pub(super) fn take_source(window: &gtk::ApplicationWindow) -> Option<gtk::Widget> {
    let (widget, pressed) = SOURCE.with(|source| source.take())?;
    let widget = widget.upgrade()?;
    (glib::monotonic_time() - pressed <= 500_000
        && widget
            .root()
            .and_downcast::<gtk::ApplicationWindow>()
            .as_ref()
            == Some(window))
    .then_some(widget)
}

mod paint {
    use super::*;

    #[derive(Default)]
    pub struct RippleLayer {
        pub(super) press: RefCell<Option<Ripple>>,
        pub(super) last_paint: std::cell::Cell<Option<i64>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RippleLayer {
        const NAME: &'static str = "HomeMusicRippleLayer";
        type Type = super::RippleLayer;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for RippleLayer {}
    impl WidgetImpl for RippleLayer {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let current = self.press.borrow();
            let Some(press) = current
                .as_ref()
                .filter(|_| animations_enabled(&*self.obj()))
            else {
                return;
            };
            let now = glib::monotonic_time();
            let elapsed = now - press.started;
            if elapsed >= FINISH_US {
                return;
            }
            let progress = (elapsed as f32 / EXPAND_US as f32).clamp(0., 1.);
            let (x, y) = (press.point.x(), press.point.y());
            let r = &press.bounds;
            let far_x = (x - r.x()).abs().max((r.x() + r.width() - x).abs());
            let far_y = (y - r.y()).abs().max((r.y() + r.height() - y).abs());
            let radius = 5. + far_x.hypot(far_y) * (1. - (1. - progress).powi(3));
            let fade = ((elapsed - FADE_AFTER_US) as f32 / (FINISH_US - FADE_AFTER_US) as f32)
                .clamp(0., 1.);
            let mut color = press.color;
            color.set_alpha(0.12 * (1. - fade));
            let disk = graphene::Rect::new(x - radius, y - radius, radius * 2., radius * 2.);
            snapshot.push_clip(&press.clip);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(
                press.bounds,
                press.corners as f32,
            ));
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(disk, radius));
            snapshot.append_color(&color, &disk);
            snapshot.pop();
            snapshot.pop();
            snapshot.pop();
            if press.test {
                let gap = self.last_paint.replace(Some(now)).map(|last| now - last);
                TEST_PRESS.with(|state| {
                    let mut state = state.borrow_mut();
                    state["painted"] = serde_json::Value::Bool(true);
                    if let Some(gap) = gap {
                        if let Some(gaps) = state["frame_gaps_us"].as_array_mut() {
                            gaps.push(gap.into());
                        }
                    }
                });
            }
        }
    }
}

glib::wrapper! {
    pub struct RippleLayer(ObjectSubclass<paint::RippleLayer>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// One input observer per native surface. Only the clipped GSK node is damaged.
pub(super) fn wrap(content: &impl IsA<gtk::Widget>) -> gtk::Overlay {
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(content));
    let layer: RippleLayer = glib::Object::new();
    layer.set_can_target(false);
    layer.set_accessible_role(gtk::AccessibleRole::Presentation);
    overlay.add_overlay(&layer);
    overlay.set_clip_overlay(&layer, true);

    let clicks = gtk::EventControllerLegacy::new();
    clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_layer = layer.downgrade();
    clicks.connect_event(move |controller, event| {
        let primary = event
            .downcast_ref::<gdk::ButtonEvent>()
            .is_some_and(|button| {
                event.event_type() == gdk::EventType::ButtonPress
                    && button.button() == gdk::BUTTON_PRIMARY
            });
        if (primary || event.event_type() == gdk::EventType::TouchBegin)
            && let (Some(overlay), Some(layer)) = (controller.widget(), weak_layer.upgrade())
            && let Some((target, origin)) = press_target(&overlay, event)
        {
            let started = glib::monotonic_time();
            SOURCE.with(|source| source.replace(Some((target.downgrade(), started))));
            if !animations_enabled(&overlay) || target.has_css_class("transport-button")
                || target.has_css_class("transport-skip")
            {
                return glib::Propagation::Proceed;
            }
            let (Some(bounds), Some(point)) = (
                target.compute_bounds(&layer),
                target.compute_point(&layer, &origin),
            ) else {
                return glib::Propagation::Proceed;
            };
            let clip = std::iter::successors(target.parent(), gtk::Widget::parent)
                .filter(|widget| {
                    widget.overflow() == gtk::Overflow::Hidden || widget.is::<gtk::ScrolledWindow>()
                })
                .filter_map(|widget| widget.compute_bounds(&layer))
                .try_fold(bounds, |clip, ancestor| clip.intersection(&ancestor));
            let Some(clip) = clip else {
                return glib::Propagation::Proceed;
            };
            let test = crate::config::test();
            if test {
                TEST_PRESS.with(|state| {
                    let mut state = state.borrow_mut();
                    let serial = state["serial"].as_u64().unwrap_or(0) + 1;
                    *state = serde_json::json!({
                        "serial": serial, "target": target.widget_name().as_str(),
                        "x": origin.x(), "y": origin.y(), "width": target.width(),
                        "painted": false, "frame_gaps_us": [],
                    });
                });
            }
            let running = layer
                .imp()
                .press
                .replace(Some(Ripple {
                    bounds,
                    point,
                    clip,
                    color: target.color(),
                    corners: corner_radius(&target),
                    started,
                    test,
                }))
                .is_some();
            layer.imp().last_paint.set(None);
            layer.queue_draw();
            if !running {
                layer.add_tick_callback(move |layer, _| {
                    let keep =
                        layer.imp().press.borrow().as_ref().is_some_and(|press| {
                            glib::monotonic_time() - press.started < FINISH_US
                        }) && animations_enabled(layer);
                    layer.queue_draw();
                    if keep {
                        glib::ControlFlow::Continue
                    } else {
                        layer.imp().press.take();
                        glib::ControlFlow::Break
                    }
                });
            }
        } else if primary || event.event_type() == gdk::EventType::TouchBegin {
            SOURCE.with(|source| source.take());
        }
        glib::Propagation::Proceed
    });
    overlay.add_controller(clicks);
    overlay
}

fn animations_enabled(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.settings().is_gtk_enable_animations()
}

fn press_target(
    overlay: &gtk::Widget,
    event: &gdk::Event,
) -> Option<(gtk::Widget, graphene::Point)> {
    let native = overlay.native()?;
    if event.surface()? != native.surface()? {
        return None;
    }
    let (x, y) = event.position()?;
    let (offset_x, offset_y) = native.surface_transform();
    let native_widget = native.dynamic_cast::<gtk::Widget>().ok()?;
    let point = graphene::Point::new((x + offset_x) as f32, (y + offset_y) as f32);
    let point = native_widget.compute_point(overlay, &point)?;
    let mut target = overlay.pick(point.x().into(), point.y().into(), gtk::PickFlags::DEFAULT)?;
    while target != *overlay {
        if target.is::<gtk::Range>() || target.has_css_class("audio-control") {
            return None;
        }
        if target.has_css_class("queue-section")
            || (target.css_name() == "row"
                && target.parent().is_some_and(|p| p.has_css_class("queue-list")))
        {
            return None;
        }
        if target.is::<gtk::Button>()
            || target.is::<gtk::Switch>()
            || target.is::<gtk::CheckButton>()
            || target.css_name() == "row"
            || target.has_css_class("artist-track")
            || target.has_css_class("queue-row")
            || target.has_css_class("media-link")
            || target.has_css_class("artwork-link")
            || target.has_css_class("seek-lyric")
        {
            let point = overlay.compute_point(&target, &point)?;
            if super::search::click_inside(&target, point.x().into(), point.y().into()) {
                return Some((target, point));
            }
        }
        target = target.parent()?;
    }
    None
}

pub(super) fn corner_radius(target: &gtk::Widget) -> f64 {
    if target.has_css_class("menu-item") {
        0.0
    } else if target.has_css_class("large-play") {
        if target.has_css_class("transport-playing") {
            12.
        } else {
            24.
        }
    } else if target.is::<gtk::Switch>()
        || ["recommendation", "quick-card", "album-tile", "now-card"]
            .iter()
            .any(|class| target.has_css_class(class))
    {
        16.0
    } else if target.css_name() == "row"
        || [
            "queue-track",
            "queue-row",
            "artist-track",
            "library-item",
            "now-action",
            "media-link",
        ]
        .iter()
        .any(|class| target.has_css_class(class))
        || target
            .parent()
            .is_some_and(|parent| parent.is::<gtk::DropDown>())
    {
        12.0
    } else {
        20.0
    }
}

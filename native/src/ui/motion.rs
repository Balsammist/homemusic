//! Bounded Material motion. GTK's animation setting is the reduced-motion gate.
use gtk::{glib, graphene, prelude::*, subclass::prelude::*};
use std::cell::{Cell, RefCell};
use std::time::Duration;

thread_local! {
    // Keep the desktop preference when temporarily disabling GTK motion in-app.
    static GATE: RefCell<Option<(bool, bool)>> = const { RefCell::new(None) };
}

pub(super) fn enabled(mode: u32) -> bool {
    mode != 0 && gtk::Settings::default().is_some_and(|s| s.is_gtk_enable_animations())
}

pub(super) fn apply(window: &gtk::Window, mode: u32) {
    let mode = mode.min(2);
    if let Some(settings) = gtk::Settings::default() {
        GATE.with(|gate| {
            let current = settings.is_gtk_enable_animations();
            let mut gate = gate.borrow_mut();
            let (mut desktop, last) = gate.unwrap_or((current, current));
            if current != last {
                desktop = current;
            }
            let next = desktop && mode != 0;
            if current != next {
                settings.set_gtk_enable_animations(next);
            }
            *gate = Some((desktop, next));
        });
    }
    let active = if !enabled(mode) {
        "motion-off"
    } else if mode == 2 {
        "motion-expressive"
    } else {
        "motion-standard"
    };
    for class in ["motion-off", "motion-standard", "motion-expressive"] {
        if class == active {
            window.add_css_class(class);
        } else {
            window.remove_css_class(class);
        }
    }
}

mod spatial {
    use super::*;

    #[derive(Default)]
    pub struct Surface {
        pub offset: Cell<f32>,
        pub generation: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Surface {
        const NAME: &'static str = "HomeMusicMotionSurface";
        type Type = super::Surface;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Surface {}
    impl BoxImpl for Surface {}
    impl WidgetImpl for Surface {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(0., self.offset.get()));
            self.parent_snapshot(snapshot);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct Surface(ObjectSubclass<spatial::Surface>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

pub(super) fn surface(child: &impl IsA<gtk::Widget>) -> Surface {
    let surface: Surface = glib::Object::builder()
        .property("orientation", gtk::Orientation::Vertical)
        .build();
    surface.set_overflow(gtk::Overflow::Hidden);
    surface.set_vexpand(child.as_ref().vexpands());
    surface.append(child);
    child
        .as_ref()
        .bind_property("visible", &surface, "visible")
        .sync_create()
        .build();
    surface
}

pub(super) fn page(widget: &impl IsA<gtk::Widget>, mode: u32) {
    let widget = widget.as_ref();
    let surface = widget.parent().and_downcast::<Surface>();
    let generation = surface.as_ref().map(|surface| {
        let generation = surface.imp().generation.get().wrapping_add(1);
        surface.imp().generation.set(generation);
        surface.imp().offset.set(0.);
        generation
    });
    widget.set_opacity(1.);
    if !enabled(mode) || !widget.is_mapped() {
        if let Some(surface) = surface {
            surface.queue_draw();
        }
        return;
    }
    let (distance, frequency, damping, duration) = if mode == 2 {
        (28., 17., 0.64, 0.49)
    } else {
        (12., 25., 1., 0.30)
    };
    let move_surface = |surface: &Surface, offset| {
        surface.imp().offset.set(offset);
        surface.queue_draw();
    };
    if let Some(surface) = &surface {
        move_surface(surface, distance);
    }
    widget.set_opacity(0.60);
    let start = glib::monotonic_time();
    let weak_surface = surface.as_ref().map(ObjectExt::downgrade);
    widget.add_tick_callback(move |widget, clock| {
        let surface = weak_surface.as_ref().and_then(gtk::glib::WeakRef::upgrade);
        if surface
            .as_ref()
            .is_some_and(|s| Some(s.imp().generation.get()) != generation)
        {
            return glib::ControlFlow::Break;
        }
        let t = ((clock.frame_time() - start) as f64 / 1_000_000.).max(0.);
        if t >= duration || !enabled(mode) || !widget.is_mapped() {
            widget.set_opacity(1.);
            if let Some(surface) = surface {
                move_surface(&surface, 0.);
            }
            return glib::ControlFlow::Break;
        }
        let effects_time = 24. * t;
        widget.set_opacity(1. - 0.40 * (1. + effects_time) * (-effects_time).exp());
        if let Some(surface) = surface {
            let k = frequency * t;
            let factor = if damping < 1. {
                let w = (1.0_f64 - damping * damping).sqrt();
                (-damping * k).exp() * ((w * k).cos() + damping / w * (w * k).sin())
            } else {
                (1. + k) * (-k).exp()
            };
            move_surface(&surface, distance * factor as f32);
        }
        glib::ControlFlow::Continue
    });
}

pub(super) fn state(widget: &gtk::Widget) -> (f64, f32) {
    let offset = widget
        .parent()
        .and_downcast::<Surface>()
        .map_or(0., |surface| surface.imp().offset.get());
    (widget.opacity(), offset)
}

#[derive(Clone, Copy)]
pub(super) enum Transition {
    Section,
    Detail(Option<graphene::Point>),
    History(isize),
    Content,
}

struct Passage {
    previous: gtk::gsk::RenderNode,
    pattern: Transition,
    progress: f32,
}

mod stage {
    use super::*;

    #[derive(Default)]
    pub struct Stage {
        pub(super) last: RefCell<Option<gtk::gsk::RenderNode>>,
        pub(super) active: RefCell<Option<Passage>>,
        pub(super) frame_gaps: RefCell<Vec<i64>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Stage {
        const NAME: &'static str = "HomeMusicNavigationStage";
        type Type = super::Stage;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Stage {}
    impl BoxImpl for Stage {}
    impl WidgetImpl for Stage {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let current = gtk::Snapshot::new();
            self.parent_snapshot(&current);
            let Some(node) = current.to_node() else {
                return;
            };
            if self.obj().settings().is_gtk_enable_animations() {
                self.last.replace(Some(node.clone()));
            } else {
                self.last.take();
            }
            let active = self.active.borrow();
            let Some(passage) = active
                .as_ref()
                .filter(|_| self.obj().settings().is_gtk_enable_animations())
            else {
                snapshot.append_node(&node);
                return;
            };
            let t = passage.progress;
            let spatial = 1. - (1. - t).powi(3);
            let width = self.obj().width() as f32;
            let height = self.obj().height() as f32;
            snapshot.push_clip(&graphene::Rect::new(0., 0., width, height));
            let (old_x, new_x, new_y, scale, anchor) = match passage.pattern {
                Transition::Section => (0., 0., 8. * (1. - spatial), 1., None),
                Transition::Detail(origin) => (0., 0., 0., 0.95 + spatial * 0.05, origin),
                Transition::History(direction) => {
                    let distance = if direction < 0 { -24. } else { 24. };
                    (-distance * spatial, distance * (1. - spatial), 0., 1., None)
                }
                Transition::Content => (0., 0., 4. * (1. - spatial), 1., None),
            };
            let center = anchor.unwrap_or_else(|| graphene::Point::new(width / 2., height / 2.));
            // A fade-through uses one translucent render layer per frame.
            // Two full-size opacity layers would require two Cairo surfaces.
            if t < 0.22 {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(old_x, 0.));
                snapshot.push_opacity(f64::from(1. - t / 0.22));
                snapshot.append_node(&passage.previous);
                snapshot.pop();
                snapshot.restore();
            } else {
                let enter = (t - 0.22) / 0.78;
                snapshot.save();
                snapshot.translate(&graphene::Point::new(
                    new_x + center.x() * (1. - scale),
                    new_y + center.y() * (1. - scale),
                ));
                snapshot.scale(scale, scale);
                snapshot.push_opacity(f64::from(1. - (1. - enter).powi(3)));
                snapshot.append_node(&node);
                snapshot.pop();
                snapshot.restore();
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Stage(ObjectSubclass<stage::Stage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Stage {
    pub(super) fn new(content: &gtk::Box) -> Self {
        let stage: Self = glib::Object::new();
        stage.add_css_class("navigation-stage");
        stage.set_overflow(gtk::Overflow::Hidden);
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        stage.append(content);
        stage
    }

    pub(super) fn transition(&self, pattern: Transition, mode: u32) {
        let imp = self.imp();
        if matches!(pattern, Transition::Content) && imp.active.borrow().is_some() {
            return;
        }
        if !enabled(mode) || !self.is_mapped() {
            imp.active.take();
            self.queue_draw();
            return;
        }
        let previous = imp
            .active
            .borrow()
            .as_ref()
            .filter(|passage| passage.progress < 0.22)
            .map(|passage| passage.previous.clone())
            .or_else(|| imp.last.borrow().clone());
        let Some(previous) = previous else {
            return;
        };
        let running = imp
            .active
            .replace(Some(Passage {
                previous,
                pattern,
                progress: 0.,
            }))
            .is_some();
        imp.frame_gaps.borrow_mut().clear();
        self.queue_draw();
        if running {
            return;
        }
        let last = Cell::new(None);
        self.add_tick_callback(move |stage, clock| {
            let imp = stage.imp();
            let now = clock.frame_time();
            let delta = last
                .replace(Some(now))
                .map_or(0, |last| (now - last).max(0));
            let mut active = imp.active.borrow_mut();
            let Some(passage) = active.as_mut() else {
                return glib::ControlFlow::Break;
            };
            let duration = match passage.pattern {
                Transition::Content => 170_000.,
                _ if mode == 2 => 300_000.,
                _ => 220_000.,
            };
            if delta > 0 && crate::config::test() {
                imp.frame_gaps.borrow_mut().push(delta);
            }
            passage.progress += delta as f32 / duration;
            stage.queue_draw();
            if passage.progress >= 1. || !enabled(mode) || !stage.is_mapped() {
                *active = None;
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Give the click and initial page a paint opportunity before binding cached rows.
    pub(super) fn after_paint(&self, callback: impl FnOnce() + 'static) {
        if !self.is_mapped() {
            glib::idle_add_local_once(callback);
            return;
        }
        let callback = std::rc::Rc::new(RefCell::new(Some(callback)));
        let fallback = callback.clone();
        glib::timeout_add_local_once(Duration::from_millis(90), move || {
            if let Some(callback) = fallback.take() {
                callback();
            }
        });
        self.add_tick_callback(move |_, _| {
            if let Some(callback) = callback.take() {
                glib::idle_add_local_once(callback);
            }
            glib::ControlFlow::Break
        });
    }

    pub(super) fn probe(&self) -> serde_json::Value {
        let imp = self.imp();
        serde_json::json!({
            "progress": imp.active.borrow().as_ref().map(|active| active.progress),
            "frame_gaps_us": *imp.frame_gaps.borrow(),
        })
    }
}

pub(super) fn reveal(revealer: &gtk::Revealer, visible: bool, mode: u32) {
    // Keep the horizontal measurement axis with motion disabled too. `None`
    // retains the child's width even when hidden; zero duration removes motion.
    revealer.set_transition_type(if revealer.has_css_class("left-panel") {
        gtk::RevealerTransitionType::SlideRight
    } else {
        gtk::RevealerTransitionType::SlideLeft
    });
    revealer.set_transition_duration(if !enabled(mode) {
        0
    } else if mode == 2 {
        240
    } else {
        180
    });
    revealer.set_reveal_child(visible);
}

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

pub(super) fn container_enabled(mode: u32) -> bool {
    mode == 2 && enabled(mode)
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
        pub scale: Cell<Option<f32>>,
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
            let scale = self.scale.get().unwrap_or(1.);
            let obj = self.obj();
            let x = obj.width() as f32 * (1. - scale) / 2.;
            let y = obj.height() as f32 * (1. - scale) / 2. + self.offset.get();
            snapshot.translate(&graphene::Point::new(x, y));
            snapshot.scale(scale, scale);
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

impl Surface {
    pub(super) fn set_pose(&self, scale: f32, offset: f32) {
        self.imp().scale.set(Some(scale));
        self.imp().offset.set(offset);
        self.queue_draw();
    }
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

#[derive(Clone)]
pub(super) struct Origin {
    bounds: graphene::Rect,
    content: Option<gtk::gsk::RenderNode>,
    radius: f32,
    scale_detail: bool,
}

#[derive(Clone)]
pub(super) enum Transition {
    Section,
    Container(Origin, bool),
    History(isize),
    Lateral(isize),
    Home,
    Content,
}

struct Passage {
    previous: gtk::gsk::RenderNode,
    pattern: Transition,
    progress: f32,
    duration_us: f32,
}

mod stage {
    use super::*;

    #[derive(Default)]
    pub struct Stage {
        pub(super) last: RefCell<Option<gtk::gsk::RenderNode>>,
        pub(super) active: RefCell<Option<Passage>>,
        pub(super) frame_gaps: RefCell<Vec<i64>>,
        pub(super) bounds: Cell<Option<graphene::Rect>>,
        pub(super) running: Cell<bool>,
        pub(super) origin: Cell<Option<graphene::Rect>>,
        pub(super) layer: glib::WeakRef<ContainerLayer>,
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
        fn unmap(&self) {
            self.active.take();
            self.last.take();
            self.parent_unmap();
        }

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
            let stage = self.obj();
            let area = stage.visible_area();
            snapshot.push_clip(&area);
            if let Transition::Lateral(direction) = passage.pattern {
                let distance = area.width() * if direction < 0 { -1. } else { 1. };
                let incoming_x = distance * (1. - spatial);
                for (offset, content) in [
                    (incoming_x - distance, &passage.previous),
                    (incoming_x, &node),
                ] {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(offset, 0.));
                    snapshot.push_clip(&area);
                    snapshot.append_color(&stage.surface_color(), &area);
                    snapshot.append_node(content);
                    snapshot.pop();
                    snapshot.restore();
                }
                snapshot.pop();
                return;
            }
            if let Transition::Container(origin, reverse) = &passage.pattern {
                let backdrop = if *reverse { &node } else { &passage.previous };
                snapshot.append_node(backdrop);
                if self.layer.upgrade().is_none() {
                    stage.paint_container(snapshot, &node, passage, origin, *reverse);
                }
                snapshot.pop();
                return;
            }
            if matches!(passage.pattern, Transition::Home) {
                let travel = t * t * (3. - 2. * t);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(0., 12. * travel));
                snapshot.append_node(&passage.previous);
                snapshot.restore();
                snapshot.push_opacity(f64::from(travel));
                snapshot.append_color(&stage.surface_color(), &area);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(0., -22. * (1. - spatial)));
                snapshot.append_node(&node);
                snapshot.restore();
                snapshot.pop();
                snapshot.pop();
                return;
            }
            let (old_x, new_x, new_y) = match passage.pattern {
                Transition::Section => (0., 0., 8. * (1. - spatial)),
                Transition::History(direction) => {
                    let distance = if direction < 0 { -24. } else { 24. };
                    (-distance * spatial, distance * (1. - spatial), 0.)
                }
                Transition::Content => (0., 0., 4. * (1. - spatial)),
                Transition::Home | Transition::Container(..) | Transition::Lateral(_) => unreachable!(),
            };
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
                snapshot.translate(&graphene::Point::new(new_x, new_y));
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
    pub(super) fn new(content: &impl IsA<gtk::Widget>) -> Self {
        let stage = Self::wrap(content);
        stage.add_css_class("navigation-stage");
        stage.set_vexpand(true);
        stage
    }

    pub(super) fn wrap(content: &impl IsA<gtk::Widget>) -> Self {
        let stage: Self = glib::Object::builder()
            .property("orientation", gtk::Orientation::Vertical)
            .build();
        stage.set_overflow(gtk::Overflow::Hidden);
        stage.set_hexpand(true);
        stage.append(content);
        stage
    }

    fn visible_area(&self) -> graphene::Rect {
        let area = graphene::Rect::new(0., 0., self.width() as f32, self.height() as f32);
        self.ancestor(gtk::ScrolledWindow::static_type())
            .and_then(|scroller| scroller.compute_bounds(self))
            .and_then(|viewport| area.intersection(&viewport))
            .unwrap_or(area)
    }

    pub(super) fn overlay(&self) -> ContainerLayer {
        let layer: ContainerLayer = glib::Object::new();
        layer.set_can_target(false);
        layer.set_accessible_role(gtk::AccessibleRole::Presentation);
        layer.imp().stage.set(Some(self));
        self.imp().layer.set(Some(&layer));
        layer
    }

    fn paint_container(
        &self, snapshot: &gtk::Snapshot, node: &gtk::gsk::RenderNode,
        passage: &Passage, origin: &Origin, reverse: bool,
    ) {
        let area = self.visible_area();
        let progress = passage.progress.clamp(0., 1.);
        let spatial = if origin.scale_detail {
            progress * progress * (3. - 2. * progress)
        } else {
            1. - (1. - progress).powi(3)
        };
        let amount = if reverse { 1. - spatial } else { spatial };
        let mix = |start: f32, end: f32| start + (end - start) * amount;
        let bounds = graphene::Rect::new(
            mix(origin.bounds.x(), area.x()),
            mix(origin.bounds.y(), area.y()),
            mix(origin.bounds.width(), area.width()),
            mix(origin.bounds.height(), area.height()),
        );
        self.imp().bounds.set(Some(bounds));
        let detail = if reverse { &passage.previous } else { node };
        let (start, finish) = if reverse {
            (24., origin.radius)
        } else {
            (origin.radius, 24.)
        };
        let corner = start + (finish - start) * spatial;
        snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(bounds, corner));
        let background = self.surface_color();
        snapshot.append_color(&background, &bounds);
        let reveal = if origin.scale_detail {
            ((amount - 0.04) / 0.34).clamp(0., 1.)
        } else {
            ((amount - 0.13) / 0.53).clamp(0., 1.)
        };
        if reveal > 0. {
            if origin.scale_detail && area.width() > 0. && area.height() > 0. {
                // Keep the entire outgoing page inside the moving bounds.
                let scale = (bounds.width() / area.width()).min(bounds.height() / area.height());
                let x = bounds.x() + (bounds.width() - area.width() * scale) * 0.5;
                let y = bounds.y() + (bounds.height() - area.height() * scale) * 0.5;
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.scale(scale, scale);
                snapshot.translate(&graphene::Point::new(-area.x(), -area.y()));
                snapshot.append_node(detail);
                snapshot.restore();
            } else {
                snapshot.append_node(detail);
            }
            if reveal < 1. {
                let mut veil = background;
                veil.set_alpha(1. - reveal);
                snapshot.append_color(&veil, &bounds);
            }
        }
        if let Some(content) = origin.content.as_ref() {
            let opacity = (1. - amount / 0.54).clamp(0., 1.);
            if opacity > 0. {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(bounds.x(), bounds.y()));
                let grow = 1. + amount * 0.25;
                snapshot.scale(grow, grow);
                snapshot.push_opacity(f64::from(opacity));
                snapshot.append_node(content);
                snapshot.pop();
                snapshot.restore();
            }
        }
        snapshot.pop();
    }

    fn redraw(&self) {
        self.queue_draw();
        if let Some(layer) = self.imp().layer.upgrade() {
            layer.queue_draw();
        }
    }

    #[allow(deprecated)] // The named CSS palette also supports GTK 4.16.
    fn surface_color(&self) -> gtk::gdk::RGBA {
        let role = if self.has_css_class("panel-motion-stage") {
            "hm_surface_container_low"
        } else {
            "hm_surface_container_lowest"
        };
        self.style_context()
            .lookup_color(role)
            .unwrap_or_else(|| gtk::gdk::RGBA::new(0.07, 0.07, 0.07, 1.))
    }

    pub(super) fn origin(&self, widget: &impl IsA<gtk::Widget>) -> Option<Origin> {
        let widget = widget.as_ref();
        let mut bounds = widget.compute_bounds(self)?;
        if bounds.width() <= 0. || bounds.height() <= 0. || !widget.is_mapped() {
            return None;
        }
        if self.imp().layer.upgrade().is_none() {
            bounds.intersection(&self.visible_area())?;
        }
        let snapshot = gtk::Snapshot::new();
        let full = bounds;
        let mut cropped = false;
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            let (x, y) = label.layout_offsets();
            let (width, height) = label.layout().pixel_size();
            if width > 0 && height > 0 {
                bounds = graphene::Rect::new(
                    full.x() + x as f32,
                    full.y() + y as f32,
                    width as f32,
                    height as f32,
                );
                snapshot.push_clip(&graphene::Rect::new(
                    0.,
                    0.,
                    bounds.width(),
                    bounds.height(),
                ));
                snapshot.translate(&graphene::Point::new(-(x as f32), -(y as f32)));
                cropped = true;
            }
        }
        gtk::WidgetPaintable::new(Some(widget)).snapshot(
            &snapshot,
            full.width().into(),
            full.height().into(),
        );
        if cropped {
            snapshot.pop();
        }
        Some(Origin {
            bounds,
            content: snapshot.to_node(),
            scale_detail: widget.widget_name() == "home-button",
            radius: if widget.has_css_class("album-tile") {
                16.
            } else {
                20.
            },
        })
    }

    pub(super) fn waiting_for_first_frame(&self) -> bool {
        self.imp()
            .active
            .borrow()
            .as_ref()
            .is_some_and(|passage| passage.progress <= 0.)
            && self.imp().bounds.get().is_none()
    }

    pub(super) fn progress(&self) -> Option<f32> {
        self.imp().active.borrow().as_ref().map(|passage| passage.progress)
    }

    pub(super) fn transition(&self, pattern: Transition, mode: u32) {
        let imp = self.imp();
        if matches!(pattern, Transition::Content) && imp.active.borrow().is_some() {
            return;
        }
        if !enabled(mode) || !self.is_mapped() {
            imp.active.take();
            imp.origin.set(None);
            imp.bounds.set(None);
            self.redraw();
            return;
        }
        let pattern = match pattern {
            Transition::Container(_, true) if mode != 2 => Transition::History(-1),
            Transition::Container(..) if mode != 2 => Transition::Section,
            pattern => pattern,
        };
        let duration_us = match pattern {
            Transition::Content => 170_000.,
            Transition::Lateral(_) => 240_000.,
            Transition::Home => 380_000.,
            Transition::Container(ref origin, _) if origin.scale_detail => 400_000.,
            Transition::Container(_, true) => 280_000.,
            Transition::Container(..) => 360_000.,
            _ => 300_000.,
        };
        let closing_home = matches!(&pattern, Transition::Container(origin, true) if origin.scale_detail);
        let previous = imp.active.borrow().as_ref()
            .filter(|passage| !closing_home && passage.progress < 0.22)
            .map(|passage| passage.previous.clone())
            .or_else(|| imp.last.borrow().clone());
        let Some(previous) = previous else {
            return;
        };
        imp.origin.set(match &pattern {
            Transition::Container(origin, _) => Some(origin.bounds),
            _ => None,
        });
        imp.active.replace(Some(Passage {
            previous,
            pattern,
            progress: 0.,
            duration_us,
        }));
        imp.frame_gaps.borrow_mut().clear();
        imp.bounds.set(None);
        self.redraw();
        if imp.running.replace(true) {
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
                imp.running.set(false);
                return glib::ControlFlow::Break;
            };
            if delta > 0 && crate::config::test() {
                imp.frame_gaps.borrow_mut().push(delta);
            }
            passage.progress += delta as f32 / passage.duration_us;
            stage.redraw();
            if passage.progress >= 1. || !enabled(mode) || !stage.is_mapped() {
                *active = None;
                imp.running.set(false);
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
            "progress": self.progress(),
            "frame_gaps_us": *imp.frame_gaps.borrow(),
            "container": imp.bounds.get().map(|r| [r.x(), r.y(), r.width(), r.height()]),
            "origin": imp.origin.get().map(|r| [r.x(), r.y(), r.width(), r.height()]),
            "lateral": imp.active.borrow().as_ref().is_some_and(|p| matches!(p.pattern, Transition::Lateral(_))),
        })
    }
}

mod containers {
    use super::*;

    #[derive(Default)]
    pub struct Layer {
        pub(super) stage: glib::WeakRef<Stage>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Layer {
        const NAME: &'static str = "HomeMusicContainerOverlay";
        type Type = super::ContainerLayer;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Layer {}
    impl WidgetImpl for Layer {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(stage) = self.stage.upgrade() else { return };
            let imp = stage.imp();
            let active = imp.active.borrow();
            let Some(passage) = active.as_ref().filter(|_| stage.settings().is_gtk_enable_animations())
                else { return };
            let Transition::Container(origin, reverse) = &passage.pattern else { return };
            let node = imp.last.borrow();
            let Some(node) = node.as_ref() else { return };
            let Some(position) = stage.compute_point(&self.obj().clone(), &graphene::Point::new(0., 0.))
                else { return };
            snapshot.translate(&position);
            stage.paint_container(snapshot, node, passage, origin, *reverse);
        }
    }
}

glib::wrapper! {
    pub struct ContainerLayer(ObjectSubclass<containers::Layer>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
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

struct ArtworkFlight {
    paintable: gtk::gdk::Paintable,
    source: graphene::Rect,
    destination: graphene::Rect,
    target: glib::WeakRef<gtk::Picture>,
    progress: f32,
}

mod art {
    use super::*;

    #[derive(Default)]
    pub struct Layer {
        pub(super) flight: RefCell<Option<ArtworkFlight>>,
        pub(super) revision: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Layer {
        const NAME: &'static str = "HomeMusicSharedArtwork";
        type Type = super::ArtworkLayer;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Layer {}
    impl WidgetImpl for Layer {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let flight = self.flight.borrow();
            let Some(flight) = flight.as_ref() else {
                return;
            };
            let t = 1. - (1. - flight.progress).powi(3);
            let mix = |a: f32, b: f32| a + (b - a) * t;
            let area = graphene::Rect::new(
                mix(flight.source.x(), flight.destination.x()),
                mix(flight.source.y(), flight.destination.y()),
                mix(flight.source.width(), flight.destination.width()),
                mix(flight.source.height(), flight.destination.height()),
            );
            snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(area, 14.));
            snapshot.translate(&graphene::Point::new(area.x(), area.y()));
            flight
                .paintable
                .snapshot(snapshot, area.width().into(), area.height().into());
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct ArtworkLayer(ObjectSubclass<art::Layer>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ArtworkLayer {
    pub(super) fn new() -> Self {
        let layer: Self = glib::Object::new();
        layer.set_can_target(false);
        layer.set_accessible_role(gtk::AccessibleRole::Presentation);
        layer
    }

    pub(super) fn cancel(&self) {
        let imp = self.imp();
        imp.revision.set(imp.revision.get().wrapping_add(1));
        if let Some(flight) = imp.flight.take() {
            if let Some(target) = flight.target.upgrade() {
                target.set_opacity(1.);
            }
            self.queue_draw();
        }
    }

    pub(super) fn progress(&self) -> Option<f32> {
        self.imp().flight.borrow().as_ref().map(|flight| flight.progress)
    }

    pub(super) fn fly(&self, picture: &gtk::Picture, target: &gtk::Picture, mode: u32) {
        if !enabled(mode) || !picture.is_mapped() {
            return;
        }
        let (Some(paintable), Some(source)) = (picture.paintable(), picture.compute_bounds(self))
        else {
            return;
        };
        let revision = self.imp().revision.get();
        let target = target.downgrade();
        let start = Cell::new(None);
        let pending = RefCell::new(Some(paintable));
        let asked = glib::monotonic_time();
        self.add_tick_callback(move |layer, clock| {
            if revision != layer.imp().revision.get() {
                return glib::ControlFlow::Break;
            }
            if !layer.is_mapped() || !enabled(mode) {
                layer.cancel();
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            if pending.borrow().is_some() {
                let Some(target) = target.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let bounds = target
                    .compute_bounds(layer)
                    .filter(|bounds| bounds.width() >= 100. && bounds.height() >= 100.);
                if let Some(destination) = bounds {
                    let paintable = pending.take().unwrap();
                    target.set_opacity(0.);
                    layer.imp().flight.replace(Some(ArtworkFlight {
                        paintable,
                        source,
                        destination,
                        target: target.downgrade(),
                        progress: 0.,
                    }));
                    start.set(Some(now));
                } else if glib::monotonic_time() - asked > 180_000 {
                    return glib::ControlFlow::Break;
                }
            }
            let mut active = layer.imp().flight.borrow_mut();
            if let Some(flight) = active.as_mut() {
                flight.progress =
                    ((now - start.get().unwrap_or(now)) as f32 / 350_000.).clamp(0., 1.);
                layer.queue_draw();
                if flight.progress == 1. {
                    drop(active);
                    layer.cancel();
                    return glib::ControlFlow::Break;
                }
            }
            glib::ControlFlow::Continue
        });
    }
}

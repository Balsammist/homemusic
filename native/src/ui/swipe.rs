//! Two-finger horizontal scrolling in the main page and right panel. A gesture belongs to
//! one axis and one navigation area until the fingers leave the touchpad.
use super::*;

#[derive(Default, Clone, Copy)]
enum Gesture {
    #[default]
    Idle,
    Pending(f64, f64),
    Ignored,
    Moving {
        direction: isize,
        offset: f64,
        index: usize,
    },
}

fn threshold(width: f64) -> f64 {
    (width * 0.15).clamp(60., 150.)
}

impl Gesture {
    fn advance(self, dx: f64, dy: f64, index: usize, len: usize, width: f64) -> Self {
        match self {
            Self::Pending(x, y) => {
                let (x, y) = (x + dx, y + dy);
                if x.abs().max(y.abs()) < 5. {
                    return Self::Pending(x, y);
                }
                let direction = if x < 0. { -1 } else { 1 };
                if x.abs() < y.abs() * 1.6
                    || index.checked_add_signed(direction).is_none_or(|i| i >= len)
                {
                    return Self::Ignored;
                }
                Self::Moving {
                    direction,
                    offset: x.abs().min(width),
                    index,
                }
            }
            Self::Moving {
                direction,
                offset,
                index: start,
            } if start == index => Self::Moving {
                direction,
                offset: (offset + dx * direction as f64).clamp(0., width),
                index,
            },
            _ => Self::Ignored,
        }
    }
}

fn nested_scroll(ui: &Ui, controller: &gtk::EventControllerScroll) -> bool {
    let Some(event) = controller.current_event() else {
        return true;
    };
    let event_surface = event.surface();
    let Some(surface) = ui
        .window
        .surface()
        .filter(|surface| Some(surface) == event_surface.as_ref())
    else {
        return true;
    };
    // Scroll events can omit coordinates on Wayland. The seat's pointer
    // tracks the position even when the event comes from its scroll device.
    let position = event.position().or_else(|| {
        let pointer = event.seat()?.pointer()?;
        surface.device_position(&pointer).map(|(x, y, _)| (x, y))
    });
    let Some((x, y)) = position else {
        return true;
    };
    let (offset_x, offset_y) = ui.window.surface_transform();
    let mut target = ui.window.pick(x + offset_x, y + offset_y, gtk::PickFlags::DEFAULT);
    while let Some(widget) = target {
        if widget == ui.navigation_stage || widget == ui.panel_revealer {
            return false;
        }
        if widget.is::<gtk::Range>() || widget.is::<gtk::SpinButton>() || widget.is::<gtk::Text>() {
            return true;
        }
        if let Some(scroll) = widget.downcast_ref::<gtk::ScrolledWindow>() {
            let a = scroll.hadjustment();
            if scroll.hscrollbar_policy() != gtk::PolicyType::Never
                && a.upper() - a.lower() > a.page_size() + 1.
            {
                return true;
            }
        }
        target = widget.parent();
    }
    true
}

pub(super) fn install(ui: &Rc<Ui>) {
    install_on(ui, &ui.navigation_stage, Area::Page);
    install_on(ui, &ui.panel_revealer, Area::Panel);
}

#[derive(Clone, Copy)]
enum Area {
    Page,
    Panel,
}

impl Area {
    fn stage(self, ui: &Ui) -> &motion::Stage {
        match self {
            Self::Page => &ui.navigation_stage,
            Self::Panel => &ui.panel_stage,
        }
    }

    fn position(self, ui: &Ui) -> (usize, usize) {
        match self {
            Self::Page => (ui.history_index.get(), ui.history.borrow().len()),
            Self::Panel => {
                let tab = ui.panel_stack.visible_child_name();
                let index = queue::PANEL_TABS.iter().position(|&name| Some(name) == tab.as_deref());
                index.map_or((0, 0), |i| (i, queue::PANEL_TABS.len()))
            }
        }
    }
}

fn install_on(ui: &Rc<Ui>, area: &impl IsA<gtk::Widget>, target: Area) {
    let controller = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let gesture = Rc::new(Cell::new(Gesture::Idle));
    let state = gesture.clone();
    controller.connect_scroll_begin(move |_| state.set(Gesture::Pending(0., 0.)));
    let state = gesture.clone();
    let owner = Rc::downgrade(ui);
    controller.connect_scroll(move |controller, dx, dy| {
        let Some(ui) = owner.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let stage = target.stage(&ui);
        if matches!(state.get(), Gesture::Idle | Gesture::Ignored) {
            return glib::Propagation::Proceed;
        }
        if controller.unit() != gdk::ScrollUnit::Surface
            || controller
                .current_event_state()
                .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
            || matches!(target, Area::Page) && viewer::inline_active()
            || stage.progress().is_some()
            || matches!(state.get(), Gesture::Pending(..)) && nested_scroll(&ui, controller)
        {
            state.set(Gesture::Ignored);
            stage.cancel_swipe();
            return glib::Propagation::Proceed;
        }
        let (index, len) = target.position(&ui);
        let next = state.get().advance(dx, dy, index, len, stage.width() as f64);
        state.set(next);
        if let Gesture::Moving {
            direction, offset, ..
        } = next
        {
            if motion::enabled(ui.motion_mode.get()) {
                stage.drag_page(-direction as f32 * offset as f32);
            }
            glib::Propagation::Stop
        } else {
            stage.cancel_swipe();
            glib::Propagation::Proceed
        }
    });
    let state = gesture.clone();
    let owner = Rc::downgrade(ui);
    controller.connect_scroll_end(move |_| {
        let Some(ui) = owner.upgrade() else { return };
        let stage = target.stage(&ui);
        if let Gesture::Moving {
            direction,
            offset,
            index,
        } = state.take()
            && index == target.position(&ui).0
            && (matches!(target, Area::Panel) || !viewer::inline_active())
            && offset >= threshold(stage.width() as f64)
        {
            match target {
                Area::Page => { ui.history_step(direction); }
                Area::Panel => ui.select_panel(queue::PANEL_TABS[index.checked_add_signed(direction).unwrap()]),
            }
        } else {
            stage.cancel_swipe();
        }
    });
    let owner = Rc::downgrade(ui);
    ui.window.connect_is_active_notify(move |window| {
        if !window.is_active()
            && let Some(ui) = owner.upgrade()
        {
            gesture.set(Gesture::Idle);
            target.stage(&ui).cancel_swipe();
        }
    });
    area.add_controller(controller);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_swipe_keeps_axis_lock_and_scales_with_page() {
        assert_eq!(threshold(320.), 60.);
        assert_eq!(threshold(1600.), 150.);
        let start = Gesture::Pending(0., 0.).advance(-3., 1., 1, 3, 800.);
        assert!(matches!(start, Gesture::Pending(..)));
        let moved = start.advance(-118., 4., 1, 3, 800.);
        assert!(matches!(moved, Gesture::Moving { direction: -1, offset, .. }
            if offset >= threshold(800.)));
        let diagonal = start.advance(-5., 5., 1, 3, 800.);
        assert!(matches!(diagonal.advance(-160., 0., 1, 3, 800.), Gesture::Ignored));
    }

    #[test]
    fn horizontal_only_with_history_and_reversible_progress() {
        let start = Gesture::Pending(0., 0.);
        for (dx, dy, index) in [(-100., 0., 0), (100., 0., 2), (9., 11., 1), (1., -100., 1)] {
            assert!(matches!(
                start.advance(dx, dy, index, 3, 900.),
                Gesture::Ignored
            ));
        }
        for direction in [-1, 1] {
            let swipe = start.advance(direction as f64 * 190., 3., 1, 3, 900.);
            assert!(
                matches!(swipe, Gesture::Moving { direction: d, offset, .. } if d == direction && offset >= threshold(900.))
            );
            assert!(
                matches!(swipe.advance(-180. * direction as f64, 0., 1, 3, 900.),
                             Gesture::Moving { offset, .. } if offset < threshold(900.))
            );
            assert!(matches!(
                swipe.advance(1., 0., 2, 3, 900.),
                Gesture::Ignored
            ));
        }
    }
}

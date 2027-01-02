//! Main-thread navigation decisions. Only the published generation crosses threads.
use std::{
    cell::{Cell, Ref, RefCell},
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Generation(u64);

impl Generation {
    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Revision(u64);

#[derive(Clone, Default)]
pub(crate) struct Latest(Arc<AtomicU64>);

impl Latest {
    pub(crate) fn accepts(&self, generation: Generation) -> bool {
        self.0.load(Ordering::Relaxed) == generation.0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Dismissing,
    BeforeFirstPaint,
    Ready,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PageAction {
    Ignore,
    WaitForDismissal,
    WaitForPaint,
    Apply { animate: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Display {
    Skip,
    Show,
    PreserveAnchor,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CollectionAction {
    pub(crate) persist: bool,
    pub(crate) display: Display,
}

#[derive(Default)]
struct Collection<T> {
    value: Option<Arc<T>>,
    received: Option<Instant>,
    fetching: bool,
    revision: Revision,
}

#[derive(Default)]
pub(crate) struct Navigation<T> {
    route: RefCell<String>,
    current: Cell<Generation>,
    latest: Latest,
    loading: Cell<bool>,
    delayed: Cell<Option<Generation>>,
    rendered_metadata: Cell<Option<Generation>>,
    dismissed: Cell<Option<Generation>>,
    closed: Cell<bool>,
    anchors: RefCell<HashMap<String, f64>>,
    collections: RefCell<HashMap<&'static str, Collection<T>>>,
}

impl<T> Navigation<T> {
    pub(crate) fn route(&self) -> Ref<'_, String> {
        self.route.borrow()
    }

    pub(crate) fn generation(&self) -> Generation {
        self.current.get()
    }

    pub(crate) fn latest(&self) -> Latest {
        self.latest.clone()
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading.get()
    }

    pub(crate) fn set_loading(&self, loading: bool) {
        self.loading.set(loading);
    }

    pub(crate) fn dismissed(&self) -> bool {
        self.dismissed.get() == Some(self.generation())
    }

    // Metadata resolution invalidates UI callbacks without cancelling a running GET.
    pub(crate) fn resolve_destination(&self) -> Generation {
        let next = self.generation().next();
        self.current.set(next);
        next
    }

    pub(crate) fn request(&self) -> Generation {
        let next = self.resolve_destination();
        self.latest.0.store(next.0, Ordering::Relaxed);
        next
    }

    pub(crate) fn navigate(&self, route: &str) {
        self.request();
        self.route.replace(route.to_owned());
        self.set_loading(
            !matches!(route, "home" | "settings" | "search")
                && !route.starts_with("artist_tracks:")
                && !route.starts_with("personal:"),
        );
    }

    pub(crate) fn close(&self) {
        if !self.closed.replace(true) {
            self.request();
            self.set_loading(false);
        }
    }

    pub(crate) fn awaiting(&self, generation: Generation) -> bool {
        !self.closed.get() && self.generation() == generation && self.loading()
    }

    pub(crate) fn finish_dismissal(&self, generation: Generation) -> bool {
        if !self.awaiting(generation) {
            return false;
        }
        self.dismissed.set(Some(generation));
        true
    }

    pub(crate) fn on_page(
        &self,
        generation: Generation,
        route: &str,
        success: bool,
        stage: Stage,
    ) -> PageAction {
        if self.closed.get() || generation != self.generation() {
            return PageAction::Ignore;
        }
        let active = self.route().as_str() == route;
        if self.loading() && active {
            if stage == Stage::Dismissing {
                return PageAction::WaitForDismissal;
            }
            if stage == Stage::BeforeFirstPaint
                && self.delayed.replace(Some(generation)) != Some(generation)
            {
                return PageAction::WaitForPaint;
            }
        }
        let finished =
            (active || route.starts_with("wave_preview:")) && self.loading.replace(false);
        PageAction::Apply {
            animate: finished && success && !self.dismissed(),
        }
    }

    pub(crate) fn render_metadata(&self, generation: Generation, identical_visible: bool) -> bool {
        let previous = self.rendered_metadata.replace(Some(generation));
        !identical_visible || previous != Some(generation)
    }

    pub(crate) fn remember_anchor(&self, pixels: f64) {
        let mut anchors = self.anchors.borrow_mut();
        if anchors.len() >= 64 {
            anchors.clear();
        }
        anchors.insert(self.route().clone(), pixels);
    }

    pub(crate) fn anchor(&self) -> Option<f64> {
        self.anchors.borrow().get(self.route().as_str()).copied()
    }

    pub(crate) fn cached(&self, route: &str) -> Option<Arc<T>> {
        self.collections.borrow().get(route)?.value.clone()
    }
}

impl<T: Default + PartialEq + Clone> Navigation<T> {
    pub(crate) fn restore(&self, route: &'static str, value: T) {
        self.collections
            .borrow_mut()
            .entry(route)
            .or_default()
            .value = Some(Arc::new(value));
    }

    pub(crate) fn fetch(
        &self,
        route: &'static str,
        refresh: bool,
        now: Instant,
    ) -> Option<Revision> {
        let mut cache = self.collections.borrow_mut();
        let entry = cache.entry(route).or_default();
        let fresh = entry
            .received
            .is_some_and(|time| now.duration_since(time) < Duration::from_secs(12));
        if self.closed.get() || entry.fetching || (!refresh && fresh) {
            return None;
        }
        entry.fetching = true;
        Some(entry.revision)
    }

    pub(crate) fn invalidate(&self, route: &'static str) {
        let mut cache = self.collections.borrow_mut();
        let entry = cache.entry(route).or_default();
        *entry = Collection {
            revision: Revision(entry.revision.0 + 1),
            ..Collection::default()
        };
    }

    pub(crate) fn on_collection(
        &self,
        route: &'static str,
        revision: Revision,
        value: Option<&T>,
        now: Instant,
    ) -> Option<CollectionAction> {
        let mut cache = self.collections.borrow_mut();
        let entry = cache.get_mut(route)?;
        if self.closed.get() || entry.revision != revision {
            return None;
        }
        entry.fetching = false;
        let had_value = entry.value.is_some();
        let first = entry.received.is_none();
        let changed = match value {
            Some(data) => {
                entry.received = Some(now);
                if entry.value.as_deref() == Some(data) {
                    false
                } else {
                    entry.value = Some(Arc::new(data.clone()));
                    true
                }
            }
            None => true,
        };
        let display = if !changed || self.route().as_str() != route {
            Display::Skip
        } else if had_value {
            Display::PreserveAnchor
        } else {
            Display::Show
        };
        Some(CollectionAction {
            persist: value.is_some() && (first || changed),
            display,
        })
    }
}

pub(crate) fn use_snapshot(kind: &str, metadata: bool, get: bool, start: bool) -> bool {
    !metadata
        && (get || kind.starts_with("wave_preview:") && start)
        && !matches!(kind, "downloads" | "download_jobs")
}

pub(crate) fn keep_snapshot(kind: &str, pending: bool, search_error: bool) -> bool {
    (!kind.starts_with("wave") || kind.starts_with("wave_preview:") && !pending)
        && !(kind.starts_with("search:") && search_error)
        && !matches!(kind, "likes" | "downloads" | "download_jobs")
}

#[cfg(test)]
#[path = "navigation/tests.rs"]
mod tests;

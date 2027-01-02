//! Queue decisions and ownership of the pending source request.
//! The pipeline remains authoritative for actual playback and position.
use std::cell::Cell;

#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    Stay,
    Play(usize),
    Advance(usize),
    ContinueWave,
    Wait,
    Autoplay,
    Stop,
}

pub(crate) struct QueueCursor {
    pub index: Option<usize>,
    pub len: usize,
    pub repeat: u8,
    pub wave: bool,
    pub pending: bool,
    pub autoplay: bool,
}

impl QueueCursor {
    pub fn next(&self, finished: bool) -> Next {
        if self.len == 0 {
            return Next::Stay;
        }
        let Some(index) = self.index else {
            return Next::Play(0);
        };
        if finished && self.repeat == 2 {
            Next::Play(index)
        } else if index + 1 < self.len {
            Next::Advance(index + 1)
        } else if self.wave {
            Next::ContinueWave
        } else if self.pending {
            Next::Wait
        } else if self.repeat != 0 {
            Next::Advance(0)
        } else if self.autoplay {
            Next::Autoplay
        } else {
            Next::Stop
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Resolving {
        paused: bool,
        position: Option<f64>,
    },
    Preroll {
        paused: bool,
        position: f64,
    },
    RetryAt(f64),
}

#[derive(Default)]
pub(crate) struct SourceRequest {
    generation: Cell<u64>,
    phase: Cell<Phase>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Restore {
    Ignore,
    Wait,
    Idle,
    Timeout,
    Seek { position: f64, paused: bool },
}

impl SourceRequest {
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub fn begin(&self, position: Option<f64>, paused: bool) -> u64 {
        self.cancel();
        self.phase.set(Phase::Resolving {
            paused,
            position: position.filter(|p| p.is_finite() && *p > 0.),
        });
        self.generation()
    }

    pub fn cancel(&self) {
        self.generation.set(self.generation().wrapping_add(1));
        self.phase.set(Phase::Idle);
    }

    pub fn paused(&self) -> Option<bool> {
        match self.phase.get() {
            Phase::Idle | Phase::RetryAt(_) => None,
            Phase::Resolving { paused, .. } | Phase::Preroll { paused, .. } => Some(paused),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.phase.set(match self.phase.get() {
            Phase::Idle | Phase::RetryAt(_) => return,
            Phase::Resolving { position, .. } => Phase::Resolving { paused, position },
            Phase::Preroll { position, .. } => Phase::Preroll { paused, position },
        });
    }

    pub fn position(&self) -> Option<f64> {
        match self.phase.get() {
            Phase::Idle => None,
            Phase::Resolving { position, .. } => position,
            Phase::Preroll { position, .. } | Phase::RetryAt(position) => Some(position),
        }
    }

    pub fn clear_position(&self) {
        if matches!(self.phase.get(), Phase::RetryAt(_)) {
            self.phase.set(Phase::Idle);
        }
    }

    // Consume exactly one result. Keep the position for retry after failure.
    pub fn resolved(&self, generation: u64) -> Option<bool> {
        let Phase::Resolving { paused, position } = self.phase.get() else {
            return None;
        };
        if generation != self.generation() {
            return None;
        }
        self.phase.set(position.map_or(Phase::Idle, Phase::RetryAt));
        Some(paused)
    }

    pub fn start_restore(&self, paused: bool) -> bool {
        let Phase::RetryAt(position) = self.phase.get() else {
            return false;
        };
        self.phase.set(Phase::Preroll { paused, position });
        true
    }

    pub fn restore(&self, generation: u64, idle: bool, ready: bool, expired: bool) -> Restore {
        let Phase::Preroll { paused, position } = self.phase.get() else {
            return Restore::Ignore;
        };
        if generation != self.generation() {
            return Restore::Ignore;
        }
        let action = if idle {
            Restore::Idle
        } else if ready {
            Restore::Seek { position, paused }
        } else if expired {
            Restore::Timeout
        } else {
            return Restore::Wait;
        };
        self.phase.set(Phase::RetryAt(position));
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_obeys_repeat_and_continuation_priority() {
        let mut q = QueueCursor {
            index: None,
            len: 0,
            repeat: 2,
            wave: true,
            pending: true,
            autoplay: true,
        };
        assert_eq!(q.next(true), Next::Stay);
        q.len = 2;
        assert_eq!(q.next(false), Next::Play(0));
        q.index = Some(0);
        assert_eq!(q.next(true), Next::Play(0));
        assert_eq!(q.next(false), Next::Advance(1));
        q.index = Some(1);
        assert_eq!(q.next(false), Next::ContinueWave);
        q.wave = false;
        assert_eq!(q.next(false), Next::Wait);
        q.pending = false;
        assert_eq!(q.next(false), Next::Advance(0));
        q.repeat = 0;
        assert_eq!(q.next(true), Next::Autoplay);
        q.autoplay = false;
        assert_eq!(q.next(true), Next::Stop);
    }

    #[test]
    fn replacement_rejects_late_results_and_seeks_once() {
        let source = SourceRequest::default();
        let old = source.begin(Some(9.), true);
        let current = source.begin(Some(21.), false);
        assert_eq!(source.resolved(old), None);
        source.set_paused(true);
        assert_eq!(source.resolved(current), Some(true));
        assert_eq!(source.resolved(current), None);
        assert!(source.start_restore(true));
        assert_eq!(source.restore(old, false, true, false), Restore::Ignore);
        assert_eq!(source.restore(current, false, false, false), Restore::Wait);
        source.set_paused(false);
        assert_eq!(
            source.restore(current, false, true, true),
            Restore::Seek {
                position: 21.,
                paused: false
            }
        );
        source.clear_position();
        assert_eq!(source.restore(current, false, true, false), Restore::Ignore);
    }

    #[test]
    fn cancel_during_resolve_or_preroll_rejects_all_callbacks() {
        for loaded in [false, true] {
            let source = SourceRequest::default();
            let id = source.begin(Some(12.), true);
            if loaded {
                assert_eq!(source.resolved(id), Some(true));
                assert!(source.start_restore(true));
            }
            source.cancel();
            source.set_paused(false);
            assert_eq!(source.resolved(id), None);
            assert_eq!(source.restore(id, false, true, false), Restore::Ignore);
            assert_eq!(source.position(), None);
            assert_eq!(source.paused(), None);
        }
    }

    #[test]
    fn interruption_keeps_retry_position_until_cancelled() {
        let source = SourceRequest::default();
        for idle in [true, false] {
            let id = source.begin(Some(13.), false);
            source.resolved(id);
            assert!(source.start_restore(false));
            assert_eq!(
                source.restore(id, idle, false, true),
                if idle {
                    Restore::Idle
                } else {
                    Restore::Timeout
                }
            );
            assert_eq!(source.position(), Some(13.));
            assert_eq!(source.paused(), None);
            source.cancel();
            assert_eq!(source.position(), None);
            assert_eq!(source.resolved(id), None);
        }
        for invalid in [0., -1., f64::INFINITY, f64::NAN] {
            let id = source.begin(Some(invalid), false);
            assert_eq!(source.resolved(id), Some(false));
            assert!(!source.start_restore(false));
        }
    }
}

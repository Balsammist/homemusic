//! One outstanding read. Invalidation during a read discards that reply and
//! schedules one fresh read, even if several writes completed in the meantime.
use serde_json::Value;

#[derive(Default)]
pub(crate) struct Mixes {
    pub(crate) snapshot: Value,
    due: Option<u64>,
    reading: bool,
    refreshing: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Update {
    pub(crate) building: bool,
    pub(crate) sidebar: bool,
    pub(crate) home: bool,
    pub(crate) reopen: bool,
}

pub(crate) fn group<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    value["groups"]
        .as_array()?
        .iter()
        .find(|g| g["id"] == id || id == "supermix" && g["kind"] == "supermix")
}

impl Mixes {
    pub(crate) fn refresh_started(&mut self) {
        self.refreshing = true;
    }

    pub(crate) fn refresh_finished(&mut self) {
        self.refreshing = false;
        self.invalidate();
    }

    pub(crate) fn invalidate(&mut self) {
        self.due = Some(0);
    }

    pub(crate) fn poll(&mut self, now: u64, enqueue: impl FnOnce() -> bool) {
        if self.reading || self.refreshing || self.due.is_none_or(|due| due > now) {
            return;
        }
        self.reading = enqueue();
        self.due = (!self.reading).then_some(now + 1);
    }

    pub(crate) fn receive(
        &mut self,
        now: u64,
        page: &str,
        result: Result<Value, String>,
    ) -> Option<Update> {
        if !std::mem::take(&mut self.reading) || self.refreshing || self.due.is_some() {
            return None;
        }
        let Ok(value) = result else {
            self.due = Some(now + 60);
            return None;
        };
        let building = value["building"] == true;
        self.due = if building {
            Some(now + 7)
        } else {
            value["next_refresh_at"]
                .as_f64()
                .map(|n| (n as u64).saturating_add(1).max(now + 7))
        };
        let update = Update {
            building,
            sidebar: self.snapshot["groups"] != value["groups"],
            home: page == "home",
            reopen: page
                .strip_prefix("personal:")
                .is_some_and(|id| group(&self.snapshot, id) != group(&value, id)),
        };
        self.snapshot = value;
        Some(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retries_after_backpressure_and_get_failure_without_duplicate_reads() {
        let mut mixes = Mixes::default();
        mixes.invalidate();
        mixes.poll(1, || false);
        mixes.poll(1, || panic!());
        mixes.poll(2, || true);
        assert!(mixes.reading);
        mixes.poll(3, || panic!());
        assert!(mixes.receive(3, "home", Err("offline".into())).is_none());
        mixes.poll(62, || panic!());
        mixes.poll(63, || true);
        assert!(
            mixes
                .receive(63, "home", Ok(json!({"building":true})))
                .unwrap()
                .building
        );
        mixes.poll(69, || panic!());
        mixes.poll(70, || true);
        assert!(mixes.reading);
    }

    #[test]
    fn stale_read_cannot_undo_refresh_or_rename() {
        for post_first in [true, false] {
            let mut mixes = Mixes::default();
            mixes.invalidate();
            mixes.poll(1, || true);
            mixes.refresh_started();
            if post_first {
                mixes.refresh_finished();
            }
            mixes.poll(2, || panic!());
            assert!(mixes.receive(3, "home", Ok(json!({"groups":[]}))).is_none());
            assert!(mixes.snapshot.is_null());
            if !post_first {
                mixes.refresh_finished();
            }
            mixes.poll(4, || true);
            mixes.invalidate();
            mixes.invalidate();
            assert!(mixes.receive(5, "home", Err("old".into())).is_none());
            mixes.poll(5, || true);
            assert!(mixes.reading);
            mixes.poll(6, || panic!());
        }
    }

    #[test]
    fn only_reopen_changed_current_group_including_supermix_alias() {
        let mut mixes = Mixes::default();
        let value = json!({"groups":[{"id":"daily","kind":"supermix"}],"next_refresh_at":25.5});
        mixes.invalidate();
        mixes.poll(1, || true);
        let update = mixes
            .receive(1, "personal:other", Ok(value.clone()))
            .unwrap();
        assert!(update.sidebar && !update.reopen && !update.home);
        mixes.poll(25, || panic!());
        mixes.poll(26, || true);
        let update = mixes.receive(26, "personal:supermix", Ok(value)).unwrap();
        assert!(!update.sidebar && !update.reopen);
        mixes.poll(32, || panic!());
        mixes.poll(33, || true);
        let update = mixes
            .receive(33, "personal:supermix", Ok(json!({"groups":[]})))
            .unwrap();
        assert!(update.sidebar && update.reopen);
        mixes.poll(1000, || panic!());
    }
}

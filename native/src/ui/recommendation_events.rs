use super::*;
use std::collections::BTreeMap;

const OUTBOX: &str = "recommendation_outbox";
const DEVICE: &str = "recommendation_device";
const LIMIT: usize = 160;
type Outbox = BTreeMap<String, Vec<Value>>;

fn pending() -> Outbox {
    serde_json::from_value(read_pref(OUTBOX)).unwrap_or_default()
}

fn save(outbox: &Outbox) -> bool {
    crate::config::update_settings(&[(OUTBOX, json!(outbox))], &[]).is_ok()
}

impl Ui {
    pub(super) fn observe_offer(&self, kind: &str, track: &Track) {
        if self.test || !self.settings.record_history.get() || track.offer.is_none() {
            return;
        }
        let ts = glib::DateTime::now_utc().unwrap().format_iso8601().unwrap().to_string();
        self.store_offer(track, json!({"event_id":unique(),"ts":ts,"kind":kind,
                                       "ref":track.reference,"nd_song_id":track.nd_song_id,"client":"native/0.3"}));
    }

    pub(super) fn store_offer(&self, track: &Track, mut event: Value) -> bool {
        let (Some(offer), Some(account), Some(scope)) =
            (track.offer.as_ref(), self.api.account_id(), self.api.profile_scope()) else { return false };
        let (Some(session), Some(item)) = (offer["session_id"].as_str(), offer["item_id"].as_str()) else { return false };
        let exposure = event["kind"] == "exposure";
        if exposure && !self.exposed_offers.borrow_mut().insert(item.to_owned()) {
            return true;
        }
        if self.exposed_offers.borrow().len() > 1024 {
            self.exposed_offers.borrow_mut().clear();
        }
        let device = match read_pref(DEVICE).as_str() {
            Some(id) => id.to_owned(),
            None => {
                let id = unique();
                if crate::config::update_settings(&[(DEVICE, json!(id))], &[]).is_err() {
                    return false;
                }
                id
            }
        };
        if exposure {
            event["event_id"] = json!(format!("e{}-{item}", device.chars().take(24).collect::<String>()));
        }
        event["device_id"] = json!(device);
        event["context"] = json!(format!("wave:{session}"));
        for field in ["request_id", "offer_id", "item_id", "session_id", "preset_id", "preset_revision",
                      "recommendation_source", "ranker_version", "model_version"] {
            if let Some(value) = offer.get(field) {
                event[field] = value.clone();
            }
        }
        let mut outbox = pending();
        let events = outbox.entry(format!("{scope}:{account}")).or_default();
        if events.len() >= LIMIT {
            let discard = events.iter().position(|event| matches!(event["kind"].as_str(), Some("progress" | "exposure")))
                .unwrap_or(0);
            events.remove(discard);
        }
        events.push(event);
        save(&outbox)
    }

    pub(super) fn flush_offers(self: &Rc<Self>) {
        if self.test || self.sending_offers.get() || !self.settings.record_history.get() {
            return;
        }
        let (Some(account), Some(scope)) = (self.api.account_id(), self.api.profile_scope()) else { return };
        let key = format!("{scope}:{account}");
        let Some(events) = pending().remove(&key).filter(|events| !events.is_empty()) else { return };
        let ids: HashSet<_> = events.iter().filter_map(|event| event["event_id"].as_str().map(str::to_owned)).collect();
        let api = self.api.clone();
        let (send, receive) = async_channel::bounded(1);
        if !self.net.run(move || {
            let response = api.post_with_status("/api/plays/events", json!({
                "expected_user_id":account,"events":events
            }), Duration::from_secs(8));
            let acknowledged = response.ok().is_some_and(|v| v["rejected"].is_array());
            let _ = send.send_blocking(acknowledged);
        }) {
            return;
        }
        self.sending_offers.set(true);
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let acknowledged = receive.recv().await.unwrap_or(false);
            if let Some(ui) = weak.upgrade() {
                ui.sending_offers.set(false);
                if acknowledged {
                    let mut outbox = pending();
                    if let Some(events) = outbox.get_mut(&key) {
                        events.retain(|event| !event["event_id"].as_str().is_some_and(|id| ids.contains(id)));
                        if events.is_empty() {
                            outbox.remove(&key);
                        }
                        save(&outbox);
                    }
                }
            }
        });
    }
}

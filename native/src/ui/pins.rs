use super::*;
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Pin {
    pub reference: String,
    pub provider: String,
    pub duration_s: Option<f64>,
}
pub(super) fn load() -> HashMap<String, Pin> {
    std::fs::read(pin_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
impl Ui {
    pub(super) fn playback_source(&self, track: &Track) -> (String, bool) {
        if let Some(pin) = self.pins.borrow().get(&track.reference) {
            return (pin.reference.clone(), false);
        }
        if let Some(checked) = track.wave_playback_ref.as_ref().or(track.vocal_language_ref.as_ref()) {
            return (checked.clone(), true);
        }
        (track.playback_ref.as_ref().unwrap_or(&track.reference).clone(), false)
    }

    pub(super) fn pinned(&self, mut t: Track) -> Track {
        if self.stars_loaded.get() {
            t.liked = self.stars.borrow().contains(&t.reference)
                || t.nd_song_id
                    .as_ref()
                    .is_some_and(|id| self.stars.borrow().contains(&format!("nd:{id}")));
        }
        if let Some(pin) = self.pins.borrow().get(&t.reference) {
            t.playback_ref = Some(pin.reference.clone());
        }
        t
    }
    pub(super) fn pin_source(self: &Rc<Self>, track: &Track, pin: Pin) -> bool {
        let path = crate::config::pin_path();
        let mut updated = self.pins.borrow().clone();
        updated.insert(track.reference.clone(), pin);
        let saved = (|| -> Result<(), String> {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let bytes = serde_json::to_vec_pretty(&updated).map_err(|error| error.to_string())?;
            let temporary = path.with_extension(format!("{}.new", unique()));
            let result = (|| -> std::io::Result<()> {
                let mut file = std::fs::OpenOptions::new().create_new(true).write(true)
                    .mode(0o600).open(&temporary)?;
                crate::config::record_change("CREATE", &temporary, "Audio source pin update");
                file.write_all(&bytes)?;
                file.sync_data()?;
                std::fs::rename(&temporary, &path)?;
                crate::config::record_change("MOVE", &temporary, "Audio source pin update committed");
                crate::config::record_change("MODIFY", &path, "Pinned audio source");
                Ok(())
            })();
            if result.is_err() && std::fs::remove_file(&temporary).is_ok() {
                crate::config::record_change("DELETE", &temporary, "Discard failed audio source pin");
            }
            result.map_err(|error| error.to_string())
        })();
        if let Err(error) = saved {
            self.notice(&format!("Не удалось закрепить запись: {error}"), true);
            return false;
        }
        *self.pins.borrow_mut() = updated;
        for t in self.queue.borrow_mut().iter_mut() {
            if t.reference == track.reference {
                *t = self.pinned(t.clone());
            }
        }
        for t in self.queue_original.borrow_mut().iter_mut() {
            if t.reference == track.reference {
                *t = self.pinned(t.clone());
            }
        }
        let index = self.index.get();
        let selected = self.current.borrow().as_ref().is_some_and(|t| t.reference == track.reference);
        if selected && index < self.queue.borrow().len() {
            let position = self.source_request.position().or_else(|| self.player.position());
            let paused = self.source_request.paused().unwrap_or_else(|| self.player.flag("pause"));
            self.open_queue_entry(index, position, paused);
        } else {
            self.save_playback();
            if self.queue_is_visible() {
                self.fill_queue_panel();
            }
        }
        true
    }
}

fn pin_path() -> String {
    crate::config::pin_path().to_string_lossy().into_owned()
}

// Explicit decisions override stale provider stars, including all known identities.
pub(super) fn favorite_refs(v: &Value) -> HashSet<String> {
    let mut refs = HashSet::new();
    for key in ["refs", "song_ids"] {
        for id in v[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            refs.insert(if key == "song_ids" {
                format!("nd:{id}")
            } else {
                id.to_string()
            });
        }
    }
    for subject in v["subjects"].as_array().into_iter().flatten() {
        if subject["target_type"] != "track" {
            continue;
        }
        let mut aliases = Vec::new();
        if let Some(r) = subject["ref"].as_str() {
            aliases.push(r.to_string());
        }
        if let Some(id) = subject["nd_id"].as_str() {
            aliases.push(format!("nd:{id}"));
        }
        for alias in subject["aliases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            aliases.push(alias.strip_prefix("ref:").unwrap_or(alias).to_string());
        }
        for alias in aliases {
            if subject["liked"] == true {
                refs.insert(alias);
            } else {
                refs.remove(&alias);
            }
        }
    }
    refs
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_unlike_overrides_provider_star_aliases() {
        let v = json!({"refs":["dz:1"],"song_ids":["abc"],"subjects":[{"target_type":"track","ref":"dz:1","nd_id":"abc","liked":false,"aliases":["ref:dz:1","nd:abc"]}]});
        assert!(favorite_refs(&v).is_empty());
    }
    #[test]
    fn pending_import_likes_are_present_without_downloads() {
        let v = json!({"subjects":[{"target_type":"track","ref":"dz:2","liked":true,"aliases":["ref:dz:2"]}]});
        assert!(favorite_refs(&v).contains("dz:2"));
    }
}

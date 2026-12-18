use super::*;
use std::collections::VecDeque;

pub(super) const PREFIX: &str = "artist-mix:";

pub(super) struct ArtistMix {
    pub reference: String,
    pub name: String,
    pub cover: String,
    direction: Vec<Track>,
}

fn reference(track: &Track) -> Option<String> {
    let reference = track.nd_artist_id.as_ref().filter(|id| !id.is_empty())
        .map(|id| format!("nd:{id}")).or_else(|| track.artist_ref.clone())?;
    valid_reference(&reference).then_some(reference)
}

fn valid_reference(reference: &str) -> bool {
    reference.split_once(':').is_some_and(|(provider, id)| !provider.is_empty()
        && !id.is_empty() && id != "." && id != ".." && reference.len() <= 64
        && reference.bytes().all(|c| c.is_ascii_alphanumeric() || b":-._".contains(&c)))
}

pub(super) fn shelf(groups: &Value) -> Vec<ArtistMix> {
    let mut names = HashSet::new();
    let mut references = HashSet::new();
    groups.as_array().into_iter().flatten().filter(|group| group["kind"] == "daily")
        .filter_map(|group| {
            let direction = api::tracks(&group["tracks"]);
            let lead = direction.first()?;
            let artist_ref = reference(lead)?;
            let name = lead.artist.trim();
            if name.is_empty() || names.contains(&name.to_lowercase()) || references.contains(&artist_ref) {
                return None;
            }
            names.insert(name.to_lowercase());
            references.insert(artist_ref.clone());
            Some(ArtistMix { reference: artist_ref, name: name.into(), cover: lead.cover(), direction })
        })
        .take(6).collect()
}

impl Ui {
    pub(super) fn artist_mix_seed(&self, route: &str) -> Option<ArtistMix> {
        let artist_ref = route.strip_prefix(PREFIX)?;
        artist_mix::shelf(&self.personal_mixes.borrow()["groups"]).into_iter()
            .find(|mix| mix.reference == artist_ref)
    }
}

pub(super) fn load(api: &Api, artist_ref: &str, direction: Option<ArtistMix>) -> Result<Value, String> {
    if !valid_reference(artist_ref) {
        return Err("Не удалось определить исполнителя".into());
    }
    let (path, seed) = if let Some(id) = artist_ref.strip_prefix("nd:") {
        (format!("/api/nd/artists/{id}"), json!({"nd_artist_id":id}))
    } else {
        (format!("/api/catalog/artist/{artist_ref}"), json!({"artist_ref":artist_ref}))
    };
    let artist = api.get_with_timeout(&path, Duration::from_secs(5)).unwrap_or_default();
    let name = artist["artist"]["name"].as_str().filter(|name| !name.trim().is_empty())
        .or_else(|| direction.as_ref().map(|mix| mix.name.as_str()))
        .ok_or("Не удалось загрузить исполнителя")?;
    let daily = direction.as_ref().map_or(&[][..], |mix| mix.direction.as_slice());
    let name_key = name.trim().to_lowercase();
    let is_lead = |track: &Track| {
        reference(track).as_deref() == Some(artist_ref) || track.artist.trim().to_lowercase() == name_key
    };
    let mut seen_refs = HashSet::new();
    let mut seen_songs = HashSet::new();
    let mut unique = |track: &Track| {
        if track.reference.is_empty() || track.title.trim().is_empty() {
            return false;
        }
        let song = (track.artist.trim().to_lowercase(), track.title.trim().to_lowercase());
        let key = track.nd_song_id.as_ref().map_or_else(|| track.reference.clone(), |id| format!("nd:{id}"));
        !seen_refs.contains(&key) && !seen_songs.contains(&song)
            && seen_refs.insert(key) && seen_songs.insert(song)
    };
    let mut lead: VecDeque<_> = api::tracks(&artist["top_tracks"]).into_iter().chain(daily.iter().cloned())
        .filter(|track| is_lead(track) && unique(track)).take(8).collect();
    if lead.is_empty() {
        return Err("Не удалось подобрать треки исполнителя".into());
    }
    let daily_related: Vec<_> = daily.iter().filter(|track| !is_lead(track)).cloned().collect();
    let mut recommended = Vec::new();
    if daily_related.len() < 8
        && let Ok(wave) = api.post_with_status("/api/wave/start", json!({
        "seed":seed, "origin":"artist_mix", "mode":"discover", "client":"native/0.4"
    }), Duration::from_secs(10)) {
        recommended = api::tracks(&wave["tracks"]);
        if let Some(session) = wave["session_id"].as_str() {
            let _ = api.post_with_status(&format!("/api/wave/{session}/retire"), json!({}), Duration::from_secs(2));
        }
    }
    let mut related: VecDeque<_> = recommended.into_iter().chain(daily_related)
        .filter(|track| !is_lead(track) && unique(track)).take(16).collect();
    let has_related = !related.is_empty();
    let mut tracks = Vec::with_capacity(lead.len() + related.len());
    while !lead.is_empty() || !related.is_empty() {
        tracks.extend(lead.pop_front());
        tracks.extend(related.pop_front());
        tracks.extend(related.pop_front());
    }
    for track in &mut tracks {
        track.offer = None;
    }
    let cover = artist["artist"]["picture_url"].as_str().or(artist["artist"]["cover_url"].as_str())
        .filter(|url| !url.is_empty()).map(str::to_owned).unwrap_or_else(|| tracks[0].cover());
    Ok(json!({"title":format!("Микс · {name}"), "cover_url":cover, "tracks":tracks, "has_related":has_related}))
}

use super::*;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

#[derive(Clone)]
pub(super) struct Store(PathBuf);

fn id(key: &str) -> String {
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

pub(super) fn disk() -> &'static Network {
    static WORKERS: OnceLock<Network> = OnceLock::new();
    WORKERS.get_or_init(|| Network::with_capacity(2, 32))
}

fn maintenance() -> &'static Network {
    static WORKER: OnceLock<Network> = OnceLock::new();
    WORKER.get_or_init(|| Network::with_capacity(1, 16))
}

fn warmer() -> &'static Network {
    static WORKER: OnceLock<Network> = OnceLock::new();
    WORKER.get_or_init(|| Network::with_capacity(1, 3))
}

static WRITES: Mutex<()> = Mutex::new(());

impl Store {
    pub(super) fn new(api: &Api) -> Option<Self> {
        let scope = api.profile_scope()?;
        let root = if crate::config::test() {
            crate::config::test_root().join("metadata")
        } else {
            crate::config::root().join("native/metadata")
        };
        Some(Self(root.join(scope)))
    }

    fn path(&self, key: &str) -> PathBuf {
        self.0.join(id(key))
    }

    pub(super) fn read<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_slice(&self.bytes(key)?).ok()
    }

    pub(super) fn bytes(&self, key: &str) -> Option<Vec<u8>> {
        fs::read(self.path(key)).ok()
    }

    pub(super) fn write<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> bool {
        serde_json::to_vec(value).is_ok_and(|bytes| self.write_bytes(key, &bytes))
    }

    fn write_bytes(&self, key: &str, bytes: &[u8]) -> bool {
        let _lock = WRITES.lock().unwrap();
        self.write_locked(key, bytes)
    }

    fn write_locked(&self, key: &str, bytes: &[u8]) -> bool {
        let path = self.path(key);
        if fs::read(&path).is_ok_and(|old| old == bytes) {
            return true;
        }
        let existed = path.exists();
        if !self.0.exists() {
            if fs::create_dir_all(&self.0).is_err() {
                return false;
            }
            crate::config::record_change("CREATE", &self.0, "metadata profile directory");
        }
        let temporary = path.with_extension("tmp");
        let result = fs::write(&temporary, bytes);
        if result.is_ok() {
            crate::config::record_change("CREATE/MODIFY", &temporary, "atomic metadata write");
        }
        if result.is_err() || fs::rename(&temporary, &path).is_err() {
            if fs::remove_file(&temporary).is_ok() {
                crate::config::record_change("DELETE", &temporary, "failed metadata write");
            }
            return false;
        }
        crate::config::record_change("MOVE", &temporary, "publish metadata");
        crate::config::record_change(
            if existed { "MODIFY" } else { "CREATE" },
            &path,
            "disk metadata",
        );
        true
    }

    pub(super) fn links(&self, root: &str, keys: &HashSet<String>) -> bool {
        let mut keys: Vec<_> = keys.iter().collect();
        keys.sort_unstable();
        self.write(&format!("links:{root}"), &keys)
    }

    fn reachable(&self, root: &str, keys: &mut HashSet<String>) {
        let links = format!("links:{root}");
        if !keys.insert(links.clone()) {
            return;
        }
        for key in self.read::<Vec<String>>(&links).unwrap_or_default() {
            keys.insert(key.clone());
            if key.starts_with("page:") || key.starts_with("artist-info:") {
                self.reachable(&key, keys);
            }
        }
    }

    fn roots(&self, kind: &str) -> HashSet<String> {
        self.read(kind).unwrap_or_default()
    }

    fn pin_saved(&self, root: String) -> bool {
        let _lock = WRITES.lock().unwrap();
        let mut saved = self.roots("saved");
        saved.insert(root);
        serde_json::to_vec(&saved).is_ok_and(|bytes| self.write_locked("saved", &bytes))
    }

    fn replace_roots(&self, kind: &str, roots: &HashSet<String>) {
        let _lock = WRITES.lock().unwrap();
        let retired = self.roots(kind).difference(roots).cloned().collect();
        if serde_json::to_vec(roots).is_ok_and(|bytes| self.write_locked(kind, &bytes)) {
            self.remove_unshared(&retired);
        }
    }

    fn remove_unshared(&self, retired: &HashSet<String>) {
        let mut discard = HashSet::new();
        let mut keep = HashSet::new();
        for root in retired {
            self.reachable(root, &mut discard);
        }
        for kind in ["temporary", "saved", "liked"] {
            for root in self.roots(kind) {
                self.reachable(&root, &mut keep);
            }
        }
        for key in discard.difference(&keep) {
            let path = self.path(key);
            if fs::remove_file(&path).is_ok() {
                crate::config::record_change("DELETE", &path, "metadata no longer referenced");
            }
        }
    }

    fn prune_unowned(&self) {
        let _lock = WRITES.lock().unwrap();
        let mut keys = HashSet::new();
        for kind in ["temporary", "saved", "liked"] {
            keys.insert(kind.to_owned());
            for root in self.roots(kind) {
                self.reachable(&root, &mut keys);
                keys.insert(root);
            }
        }
        let retained: HashSet<_> = keys.iter().map(|key| self.path(key)).collect();
        let mut unowned: Vec<_> = fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let meta = entry.metadata().ok()?;
                if !meta.is_file() || retained.contains(&path) {
                    return None;
                }
                Some((path, meta.len(), meta.modified().ok()?))
            })
            .collect();
        unowned.sort_unstable_by_key(|(_, _, time)| *time);
        let mut bytes = unowned.iter().map(|(_, size, _)| size).sum::<u64>();
        for (path, size, time) in unowned {
            let age = time.elapsed().unwrap_or_default();
            if (age >= Duration::from_secs(86400)
                || bytes > 128 * 1024 * 1024 && age >= Duration::from_secs(60))
                && fs::remove_file(&path).is_ok()
            {
                bytes = bytes.saturating_sub(size);
                crate::config::record_change("DELETE", &path, "unowned metadata cache eviction");
            }
        }
    }

    pub(super) fn record_art(&self, api: &Api, url: &str, keys: &mut HashSet<String>) -> bool {
        let key = art_key(api, url);
        keys.insert(key.clone());
        let cached = fs::metadata(self.path(&key)).ok();
        cached
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(86400))
            || api
                .image_for_metadata(url)
                .is_ok_and(|bytes| self.write_bytes(&key, &bytes))
            || cached.is_some()
    }
}

pub(super) fn art_key(api: &Api, url: &str) -> String {
    let url = if url.starts_with('/') {
        format!("{}{url}", api.base)
    } else {
        url.into()
    };
    format!("art:{url}")
}

fn catalog_cover(value: &Value) -> Option<&str> {
    ["cover_small_url", "cover_url"]
        .into_iter()
        .filter_map(|field| value[field].as_str())
        .find(|url| !url.is_empty())
}

pub(super) fn cached_art(api: &Api, url: &str) -> Option<Vec<u8>> {
    let store = Store::new(api)?;
    if let Some(reference) = url.strip_prefix("metadata:") {
        let catalog: Value = store.read(&format!("catalog:{reference}"))?;
        store.bytes(&art_key(api, catalog_cover(&catalog)?))
    } else {
        store.bytes(&art_key(api, url))
    }
}

pub(super) fn track_key(track: &Track, kind: &str) -> String {
    format!("{kind}:{}", track.reference)
}

pub(super) fn artist_info_key(track: &Track) -> String {
    format!("artist-info:{}", track.artist.trim().to_lowercase())
}

fn track_pages(track: &Track) -> [Option<String>; 2] {
    [
        track
            .album_ref
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| route(r, false))
            .or_else(|| {
                track
                    .nd_album_id
                    .as_ref()
                    .map(|id| format!("/api/nd/albums/{id}"))
            }),
        track
            .artist_ref
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| route(r, true))
            .or_else(|| {
                track
                    .nd_artist_id
                    .as_ref()
                    .map(|id| format!("/api/nd/artists/{id}"))
            }),
    ]
}

fn route(reference: &str, artist: bool) -> String {
    match (reference.strip_prefix("nd:"), artist) {
        (Some(id), true) => format!("/api/nd/artists/{id}"),
        (Some(id), false) => format!("/api/nd/albums/{id}"),
        (None, true) => format!("/api/catalog/artist/{reference}"),
        (None, false) => format!("/api/catalog/album/{reference}"),
    }
}

pub(super) fn is_page(path: &str) -> bool {
    [
        "/api/catalog/artist/",
        "/api/nd/artists/",
        "/api/catalog/album/",
        "/api/nd/albums/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
}

pub(super) fn page_key(path: &str) -> String {
    format!("page:{path}")
}

fn page_art(value: &Value) -> HashSet<String> {
    let mut objects = vec![value, &value["artist"], &value["album"]];
    for field in [
        "albums",
        "singles",
        "compilations",
        "appearances",
        "top_tracks",
        "tracks",
    ] {
        objects.extend(value[field].as_array().into_iter().flatten());
    }
    let mut urls = HashSet::new();
    for object in objects {
        let artwork = [
            "cover_url",
            "cover_small_url",
            "picture_url",
            "picture_small_url",
        ]
        .into_iter()
        .filter_map(|field| object[field].as_str().filter(|url| !url.is_empty()));
        urls.extend(artwork.map(str::to_owned));
        if let Some(id) = object["cover_art"].as_str().filter(|id| !id.is_empty()) {
            urls.insert(format!("/api/nd/cover/{id}?size=96"));
        }
    }
    urls
}

fn save_page_art(
    store: &Store,
    api: &Api,
    path: &str,
    value: &Value,
    active: &impl Fn() -> bool,
) -> bool {
    let mut keys = page_art(value)
        .iter()
        .map(|url| art_key(api, url))
        .collect::<HashSet<_>>();
    let mut complete = true;
    if let Some(name) = value["artist"]["name"].as_str() {
        let artist = Track {
            artist: name.into(),
            ..Track::default()
        };
        let key = artist_info_key(&artist);
        keys.insert(key);
    }
    complete &= store.links(&page_key(path), &keys);
    for url in page_art(value) {
        if !active() {
            return false;
        }
        complete &= store.record_art(api, &url, &mut keys);
    }
    if active()
        && let Some(name) = value["artist"]["name"].as_str()
    {
        let artist = Track {
            artist: name.into(),
            ..Track::default()
        };
        details::warm_artist(store, api, &artist);
    }
    complete
}

fn warm_page(store: &Store, api: &Api, path: &str, active: &impl Fn() -> bool) -> (bool, bool) {
    if !active() {
        return (false, false);
    }
    let key = page_key(path);
    let response = api.get_with_timeout(path, Duration::from_secs(8));
    let value = response
        .ok()
        .filter(Value::is_object)
        .map(|value| {
            if path.starts_with("/api/nd/artists/") && active() {
                artist::complete_artist(api, value)
            } else {
                value
            }
        })
        .filter(|value| active() && store.write(&key, value))
        .or_else(|| store.read::<Value>(&key));
    value.map_or((false, false), |value| {
        (true, save_page_art(store, api, path, &value, active))
    })
}

fn warm_track(
    store: &Store,
    api: &Api,
    track: &Track,
    active: impl Fn() -> bool,
) -> Vec<&'static str> {
    let root = track_key(track, "track");
    let mut keys = ["lyrics", "info", "sources", "catalog"]
        .map(|kind| track_key(track, kind))
        .into_iter()
        .collect::<HashSet<_>>();
    keys.insert(root.clone());
    keys.insert(artist_info_key(track));
    for path in track_pages(track).into_iter().flatten() {
        keys.insert(page_key(&path));
    }
    let original_cover = track.cover();
    if !original_cover.is_empty() && !original_cover.starts_with("metadata:") {
        keys.insert(art_key(api, &original_cover));
    }
    let mut missing = Vec::new();
    if !store.links(&root, &keys) {
        missing.push("связи метаданных");
    }
    if !store.write(&root, track) {
        missing.push("карточка трека");
    }
    if !details::warm_lyrics(store, track) {
        missing.push("текст песни");
    }
    if !active() {
        return missing;
    }
    if !audio_sources::warm_sources(store, api, track) {
        missing.push("список источников");
    }
    if !active() {
        return missing;
    }
    if !details::warm_info(store, track) {
        missing.push("о треке");
    }
    if !active() {
        return missing;
    }
    let catalog_key = track_key(track, "catalog");
    let catalog = api
        .get_with_timeout(
            &format!("/api/catalog/track/{}", track.reference),
            Duration::from_secs(5),
        )
        .ok()
        .filter(|value| store.write(&catalog_key, value))
        .or_else(|| store.read::<Value>(&catalog_key));
    let catalog = catalog.as_ref();
    let mut enriched = track.clone();
    if let Some(value) = catalog {
        if enriched.album_ref.is_none() {
            enriched.album_ref = value["album_ref"].as_str().map(str::to_owned);
        }
        if enriched.artist_ref.is_none() {
            enriched.artist_ref = value["artist_ref"].as_str().map(str::to_owned);
        }
    }
    let cover = if original_cover.starts_with("metadata:") {
        catalog.and_then(catalog_cover).unwrap_or_default()
    } else {
        &original_cover
    };
    let large_cover = enriched
        .cover_url
        .as_deref()
        .filter(|url| !url.is_empty() && *url != cover)
        .or_else(|| {
            catalog
                .and_then(|value| value["cover_url"].as_str())
                .filter(|url| !url.is_empty() && *url != cover)
        });
    let [album, artist] = track_pages(&enriched);
    keys.extend(
        [&album, &artist]
            .into_iter()
            .flatten()
            .map(|path| page_key(path)),
    );
    if !cover.is_empty() {
        keys.insert(art_key(api, cover));
    }
    if let Some(url) = large_cover {
        keys.insert(art_key(api, url));
    }
    store.links(&root, &keys);
    if !active() {
        return missing;
    }
    let cover_saved = !cover.is_empty() && store.record_art(api, cover, &mut keys);
    let large_saved =
        large_cover.is_some_and(|url| active() && store.record_art(api, url, &mut keys));
    if !cover_saved && !large_saved {
        missing.push("обложка трека");
    }
    if !active() {
        return missing;
    }
    let (biography, portrait) = details::warm_artist(store, api, &enriched);
    if !biography {
        missing.push("сведения об исполнителе");
    }
    let mut portrait_saved = portrait;
    for (path, title, art) in [
        (album, "альбом", "обложка альбома"),
        (
            artist,
            "страница исполнителя",
            "обложки релизов исполнителя",
        ),
    ] {
        if !active() {
            break;
        }
        if let Some(path) = path {
            keys.insert(page_key(&path));
            let (page, artwork) = warm_page(store, api, &path, &active);
            if !page {
                missing.push(title);
            } else if !artwork {
                missing.push(art);
            }
            if path.contains("/artist/") || path.contains("/artists/") {
                portrait_saved |= store.read::<Value>(&page_key(&path)).is_some_and(|value| {
                    ["picture_url", "cover_url", "picture_small_url"]
                        .into_iter()
                        .filter_map(|field| value["artist"][field].as_str())
                        .any(|url| store.path(&art_key(api, url)).is_file())
                });
            }
        } else {
            missing.push(title);
        }
    }
    if !portrait_saved {
        missing.push("фото исполнителя");
    }
    if !store.links(&root, &keys) && !missing.contains(&"связи метаданных") {
        missing.push("связи метаданных");
    }
    missing
}

#[derive(Default)]
pub(super) struct QueueWarm {
    current: Option<String>,
    next: Option<String>,
    recent: Option<(String, Instant)>,
    revision: Arc<std::sync::atomic::AtomicU64>,
    pending: Vec<Track>,
    warmed: Arc<Mutex<VecDeque<(String, Instant)>>>,
    retained: Option<HashSet<String>>,
    liked: VecDeque<String>,
    next_prune: Option<Instant>,
}

impl Ui {
    pub(super) fn warm_metadata(&self) {
        if crate::config::test() && std::env::var_os("HOMEMUSIC_TEST_METADATA").is_none() {
            return;
        }
        let Some(store) = Store::new(&self.api) else {
            return;
        };
        let current = self.current.borrow();
        let queue = self.queue.borrow();
        let next = current.as_ref().and_then(|_| {
            if self.repeat.get() == 2 {
                return None;
            }
            queue
                .get(self.index.get() + 1)
                .or_else(|| (self.repeat.get() == 1).then(|| queue.first()).flatten())
        });
        let mut state = self.metadata_warm.borrow_mut();
        let key = |track: &Track| track_key(track, "track");
        let current_key = current.as_ref().map(key);
        let next_key = next.map(key);
        let changed = state.current != current_key || state.next != next_key;
        let expired = state
            .recent
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until);
        if changed || expired {
            if state.current != current_key {
                state.recent = state
                    .current
                    .take()
                    .map(|key| (key, Instant::now() + Duration::from_secs(30)));
            } else if expired {
                state.recent = None;
            }
            state.current = current_key;
            state.next = next_key;
            if changed {
                state.pending = current.iter().chain(next).cloned().collect();
                state.revision.fetch_add(1, Ordering::Relaxed);
            }
            let retained = state
                .current
                .iter()
                .chain(state.next.iter())
                .chain(state.recent.as_ref().map(|(key, _)| key))
                .cloned()
                .collect::<HashSet<_>>();
            state.retained = Some(retained);
        }
        if let Some(retained) = state.retained.clone() {
            let update = store.clone();
            if maintenance().run(move || update.replace_roots("temporary", &retained)) {
                state.retained = None;
            }
        }
        if state.next_prune.is_none_or(|due| Instant::now() >= due)
            && maintenance().run(move || store.prune_unowned())
        {
            state.next_prune = Some(Instant::now() + Duration::from_secs(600));
        }
        if let Some(track) = state.pending.first().cloned() {
            let revision = state.revision.clone();
            let version = revision.load(Ordering::Relaxed);
            let api = self.api.clone();
            let warmed = state.warmed.clone();
            if warmer().run(move || {
                let active = || revision.load(Ordering::Relaxed) == version;
                if active()
                    && let Some(store) = Store::new(&api)
                {
                    let root = track_key(&track, "track");
                    let recently_warmed = warmed
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(key, until)| key == &root && Instant::now() < *until);
                    if recently_warmed && store.path(&root).is_file() {
                        return;
                    }
                    warm_track(&store, &api, &track, active);
                    if active() {
                        let mut warmed = warmed.lock().unwrap();
                        warmed.push_back((root, Instant::now() + Duration::from_secs(120)));
                        while warmed.len() > 8 {
                            warmed.pop_front();
                        }
                    } else {
                        let _ = maintenance().run(move || {
                            let _lock = WRITES.lock().unwrap();
                            store.remove_unshared(&HashSet::from([track_key(&track, "track")]));
                        });
                    }
                }
            }) {
                state.pending.remove(0);
            }
        } else if let Some(path) = state.liked.front().cloned() {
            let api = self.api.clone();
            if warmer().run(move || {
                if let Some(store) = Store::new(&api) {
                    let key = page_key(&path);
                    let active = || store.roots("liked").contains(&key);
                    if active() {
                        warm_page(&store, &api, &path, &active);
                    }
                }
            }) {
                state.liked.pop_front();
            }
        }
    }

    pub(super) fn retain_liked_artists(&self, value: &Value) {
        if crate::config::test() && std::env::var_os("HOMEMUSIC_TEST_METADATA").is_none() {
            return;
        }
        let Some(store) = Store::new(&self.api) else {
            return;
        };
        let paths: Vec<_> = value["subjects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["target_type"] == "artist" && item["liked"] == true)
            .filter_map(|item| {
                item["ref"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .map(|reference| route(reference, true))
                    .or_else(|| {
                        item["nd_id"]
                            .as_str()
                            .map(|id| format!("/api/nd/artists/{id}"))
                    })
            })
            .collect();
        let roots = paths
            .iter()
            .map(|path| page_key(path))
            .collect::<HashSet<_>>();
        if maintenance().run(move || store.replace_roots("liked", &roots)) {
            self.metadata_warm.borrow_mut().liked = paths.into();
        }
    }

    pub(super) fn refresh_liked_artist_art(api: &Api, path: &str, value: &Value) {
        let Some(store) = Store::new(api) else { return };
        let api = api.clone();
        let value = value.clone();
        let path = path.to_owned();
        warmer().run(move || {
            let key = page_key(&path);
            let active = || store.roots("liked").contains(&key);
            if active() {
                save_page_art(&store, &api, &path, &value, &active);
            }
        });
    }

    pub(super) fn download_metadata(self: &Rc<Self>, track: Track) {
        let api = self.api.clone();
        let Some(store) = Store::new(&api) else {
            self.notice("Подключитесь к HomeMusic, чтобы скачать метаданные", true);
            return;
        };
        let (send, receive) = async_channel::bounded(1);
        if !details::reader_workers().run(move || {
            let missing = if store.pin_saved(track_key(&track, "track")) {
                warm_track(&store, &api, &track, || true)
            } else {
                vec!["запись постоянного кэша"]
            };
            let _ = send.send_blocking(missing);
        }) {
            self.notice("Очередь загрузки метаданных занята", true);
            return;
        }
        self.notice("Сохраняем метаданные…", false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let (Ok(missing), Some(ui)) = (receive.recv().await, weak.upgrade()) {
                if missing.is_empty() {
                    ui.notice("Метаданные сохранены", false);
                } else {
                    ui.notice(&format!("Отсутствуют: {}", missing.join(", ")), true);
                }
            }
        });
    }
}

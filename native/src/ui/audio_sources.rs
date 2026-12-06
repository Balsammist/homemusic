use super::*;
use std::path::{Path, PathBuf};

const LOCAL_PREFIX: &str = "local-file:";
const AUDIO_EXTENSIONS: &[&str] = &[
    "aac", "aiff", "alac", "flac", "m4a", "mp3", "oga", "ogg", "opus", "wav", "wma", "webm",
];

fn local_directory() -> PathBuf {
    if crate::config::test() {
        crate::config::test_root().join("audio-sources")
    } else {
        crate::config::pin_path().with_file_name("audio-sources")
    }
}

fn local_path(reference: &str) -> Option<PathBuf> {
    let name = reference.strip_prefix(LOCAL_PREFIX)?;
    let (id, ext) = name.rsplit_once('.')?;
    if id.is_empty()
        || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || !AUDIO_EXTENSIONS.contains(&ext)
    {
        return None;
    }
    Some(local_directory().join(name))
}

#[derive(Clone, Debug)]
struct Source {
    reference: String,
    provider: String,
    title: String,
    duration: Option<f64>,
    bitrate: Option<u64>,
    size: Option<f64>,
    size_estimated: bool,
    format: Option<String>,
    device_local: bool,
    downloaded: bool,
}

impl Source {
    fn from_value(v: &Value) -> Option<Self> {
        let provider = v["provider"].as_str().unwrap_or("").to_string();
        let reference = v["source_ref"]
            .as_str()
            .or_else(|| v["ref"].as_str())
            .map(str::to_owned)
            .or_else(|| Some(format!("file:{provider}:{}", v["provider_id"].as_str()?)))?
            .to_string();
        Some(Self {
            reference,
            provider,
            title: text(v, "title"),
            duration: duration(&v["duration_s"]),
            bitrate: positive_number(&v["bitrate_kbps"]).map(|n| n.round() as u64),
            size: positive_number(&v["size_bytes"])
                .map(|n| n / 1_000_000.)
                .or_else(|| positive_number(&v["extra"]["size_mb"]))
                .or_else(|| {
                    positive_number(&v["extra"]["size_estimate_bytes"]).map(|n| n / 1_000_000.)
                }),
            size_estimated: v["size_bytes"].is_null()
                && v["extra"]["size_mb"].is_null()
                && !v["extra"]["size_estimate_bytes"].is_null(),
            format: v["format"]
                .as_str()
                .or_else(|| v["codec"].as_str())
                .or_else(|| v["extra"]["audio_ext"].as_str())
                .filter(|s| !s.is_empty() && *s != "none")
                .map(str::to_ascii_uppercase),
            device_local: v["kind"] == "local" || v["on_device"] == true,
            downloaded: v["downloaded"] == true,
        })
    }

    fn caption(&self) -> String {
        match (self.device_local, self.downloaded, self.provider.as_str()) {
            (true, _, _) => "Локально".into(),
            (_, true, source) if !source.is_empty() => source.into(),
            (_, true, _) => "Библиотека HomeMusic".into(),
            (_, _, "") => "HomeMusic".into(),
            (_, _, source) => source.into(),
        }
    }

    fn facts(&self) -> String {
        let mut parts = Vec::new();
        if let Some(format) = &self.format {
            parts.push(format.clone());
        }
        let derived = self
            .size
            .zip(self.duration)
            .map(|(mb, seconds)| (mb * 8000. / seconds).round() as u64);
        if let Some(bitrate) = self.bitrate {
            parts.push(format!("{bitrate} кбит/с"));
        } else if let Some(bitrate) = derived {
            parts.push(format!("≈ {bitrate} кбит/с"));
        }
        if let Some(size) = self.size {
            parts.push(format!(
                "{}{size:.1} МБ",
                if self.size_estimated { "≈ " } else { "" }
            ));
        }
        parts.join(" · ")
    }

    fn tooltip(&self) -> String {
        [
            self.format.is_none().then_some("формат"),
            self.bitrate.is_none().then_some("точный битрейт"),
            self.size.is_none().then_some("размер"),
            self.duration.is_none().then_some("длительность"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
    }
}

fn positive_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n > 0.)
}

fn duration(value: &Value) -> Option<f64> {
    positive_number(value).filter(|n| *n <= 24. * 60. * 60.)
}

fn duration_matches(candidate: Option<f64>, canonical: Option<f64>) -> bool {
    candidate
        .zip(canonical)
        .is_some_and(|(a, b)| (a - b).abs() <= 2.0_f64.max(b * 0.01))
}

fn probe_local(path: &Path) -> Result<Value, String> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=format_name,duration,size,bit_rate:stream=codec_name,bit_rate",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .map_err(|error| format!("Не удалось проверить аудио через ffprobe: {error}"))?;
    let result: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Не удалось прочитать параметры аудиофайла".to_string())?;
    let codec = result["streams"][0]["codec_name"].as_str();
    if !output.status.success() || codec.is_none() {
        return Err("В выбранном файле нет доступной звуковой дорожки".into());
    }
    let file = std::fs::metadata(path).map_err(|error| error.to_string())?;
    let format = result["format"]["format_name"].as_str().and_then(|names| {
        if names.starts_with("mov,")
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("m4a"))
        {
            Some("m4a")
        } else {
            names.split(',').next()
        }
    });
    let bitrate = positive_number(&result["streams"][0]["bit_rate"])
        .or_else(|| positive_number(&result["format"]["bit_rate"]))
        .map(|n| (n / 1000.).round());
    Ok(json!({
        "kind": "local", "provider": "local", "local_path": path,
        "duration_s": duration(&result["format"]["duration"]),
        "codec": codec, "format": format, "bitrate_kbps": bitrate,
        "size_bytes": file.len()
    }))
}

pub(super) fn resolve_local(reference: &str) -> Result<Value, String> {
    let path = local_path(reference).ok_or("Недопустимый идентификатор аудиофайла")?;
    let mut source = probe_local(&path)?;
    source["source_ref"] = json!(reference);
    Ok(source)
}

fn track_file_prefix(track: &Track) -> String {
    // Stable across sessions, platforms and releases, unlike a process hash.
    let key = track
        .reference
        .bytes()
        .fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    format!("{key:016x}-")
}

fn import_local(path: &Path, prefix: &str) -> Result<Source, String> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !AUDIO_EXTENSIONS.contains(&ext.as_str()) {
        return Err("Выберите аудиофайл поддерживаемого формата".into());
    }
    let mut source = probe_local(path)?;
    let reference = format!("{LOCAL_PREFIX}{prefix}{}.{ext}", unique());
    let managed = local_path(&reference).ok_or("Не удалось создать имя для аудиофайла")?;
    let directory = local_directory();
    if !directory.exists() {
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        crate::config::record_change("CREATE", &directory, "HomeMusic local audio sources");
    }
    let partial = managed.with_extension("partial");
    let result = (|| -> std::io::Result<()> {
        std::fs::copy(path, &partial)?;
        crate::config::record_change("CREATE", &partial, "HomeMusic local audio import");
        std::fs::rename(&partial, &managed)?;
        crate::config::record_change("MOVE", &partial, "HomeMusic local audio import committed");
        crate::config::record_change("CREATE", &managed, "HomeMusic local audio source");
        Ok(())
    })();
    if let Err(error) = result {
        if std::fs::remove_file(&partial).is_ok() {
            crate::config::record_change("DELETE", &partial, "Failed local audio import");
        }
        return Err(format!("Не удалось сохранить аудиофайл: {error}"));
    }
    source["source_ref"] = json!(reference);
    Source::from_value(&source).ok_or_else(|| "Не удалось сохранить параметры аудиофайла".into())
}

pub(super) fn latest_download(api: &Api, reference: &str) -> Option<Value> {
    let list = api
        .query_with_timeout(
            "/api/downloads",
            &[("track_ref", reference), ("limit", "3")],
            Duration::from_secs(5),
        )
        .ok()?;
    list.as_array()?
        .iter()
        .find(|job| job["track_ref"] == reference)
        .cloned()
        .or(Some(Value::Null))
}

pub(super) fn download_pending(value: &Value) -> bool {
    matches!(
        value["status"].as_str(),
        Some("queued" | "searching" | "downloading" | "tagging" | "importing")
    )
}

impl Ui {
    pub(super) fn probe_current_download(&self) {
        let Some(reference) = self
            .current
            .borrow()
            .as_ref()
            .map(|track| track.reference.clone())
        else {
            return;
        };
        let api = self.api.clone();
        let tx = self.tx.clone();
        if self.enrichment.run(move || {
            let value = latest_download(&api, &reference);
            let _ = tx.send_blocking(Event::CurrentDownload(reference, value));
        }) {
            self.source_download_probe
                .set(Some(std::time::Instant::now()));
        }
    }

    pub(super) fn receive_audio_source(&self, value: &Value) {
        *self.source_selection.borrow_mut() = value.clone();
        self.update_audio_source_badge();
    }

    pub(super) fn update_audio_source_badge(&self) {
        let value = self.source_selection.borrow();
        let download = self.source_download.borrow();
        let pending = download_pending(&download);
        let remote_download = value["downloaded"] == true;
        self.source_downloading.set_visible(pending);
        let downloaded = remote_download || download["status"] == "done";
        self.source_icon.set_text(glyph(if downloaded {
            "folder-download-symbolic"
        } else {
            "audio-volume-high-symbolic"
        }));
        self.source_icon.set_opacity(if pending { 0. } else { 1. });
        let caption = Source::from_value(&value)
            .map(|source| source.caption())
            .or_else(|| {
                (!value.is_null()).then(|| value["provider"].as_str().unwrap_or("HomeMusic").into())
            })
            .or_else(|| download["provider"].as_str().map(str::to_owned));
        self.source_label.set_visible(caption.is_some());
        self.source_label.set_tooltip_text(caption.as_deref());
        if let Some(caption) = caption {
            self.source_label.set_text(&format!("· {caption}"));
        }
    }

    pub(super) fn audio_sources(self: &Rc<Self>, track: &Track) -> gtk::Box {
        let page = vbox(12);
        let toolbar = hbox(12);
        let hint = label("Записи для этого трека", "section-title");
        hint.set_hexpand(true);
        hint.set_halign(gtk::Align::Start);
        toolbar.append(&hint);
        let import = button(
            "Добавить аудиофайл",
            Some("document-open-symbolic"),
            "tonal",
        );
        import.set_widget_name("audio-import");
        toolbar.append(&import);
        page.append(&toolbar);
        let status = label("Ищем доступные записи…", "muted");
        status.set_wrap(true);
        status.set_halign(gtk::Align::Start);
        status.set_widget_name("audio-sources-status");
        page.append(&status);
        let list = vbox(4);
        page.append(
            &gtk::ScrolledWindow::builder()
                .vexpand(true)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&list)
                .build(),
        );

        let data = Rc::new(RefCell::new(Vec::new()));
        let canonical = Rc::new(Cell::new(track.duration_s.filter(|n| *n > 0.)));
        let weak = Rc::downgrade(self);
        let original = track.clone();
        let rows = Rc::new({
            let data = data.clone();
            let canonical = canonical.clone();
            let list = list.downgrade();
            move || {
                let (Some(u), Some(list)) = (weak.upgrade(), list.upgrade()) else {
                    return;
                };
                u.render_audio_sources(&list, &original, &data.borrow(), canonical.get());
            }
        });
        let lookup = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(self);
        let original = track.clone();
        let updates = rows.clone();
        let change_status = status.downgrade();
        let cache = data.clone();
        let baseline = canonical.clone();
        page.connect_map(move |_| {
            let Some(u) = weak.upgrade() else { return };
            updates();
            if lookup.replace(true) {
                return;
            }
            let api = u.api.clone();
            let original = original.clone();
            let query = format!("{} - {}", original.artist, original.title);
            let current = u
                .current
                .borrow()
                .as_ref()
                .filter(|t| t.reference == original.reference)
                .map(|_| u.source_selection.borrow().clone())
                .unwrap_or_default();
            let pin = u.pins.borrow().get(&original.reference).cloned();
            let prefetch = u.now_lyrics.prefetch(&original);
            let (tx, rx) = async_channel::bounded(1);
            let launched = details::reader_workers().run(move || {
                if tx.is_closed() {
                    return;
                }
                let mut sources = Vec::new();
                let prefix = track_file_prefix(&original);
                if let Ok(files) = std::fs::read_dir(local_directory()) {
                    for file in files.flatten() {
                        let name = file.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with(&prefix)
                            && let Ok(v) = resolve_local(&format!("{LOCAL_PREFIX}{name}"))
                            && let Some(local) = Source::from_value(&v)
                        {
                            sources.push(local);
                        }
                    }
                }
                if let Some(pin) = pin.filter(|pin| !pin.reference.starts_with(LOCAL_PREFIX))
                    && current["source_ref"] != pin.reference
                    && let Ok(value) = api.query_with_timeout(
                        "/api/listen",
                        &[("ref", &pin.reference)],
                        Duration::from_secs(8),
                    )
                    && let Some(source) = Source::from_value(&value)
                {
                    sources.push(source);
                }
                if let Some(source) = Source::from_value(&current) {
                    sources.push(source);
                }
                if let Some(id) = original.nd_song_id.as_deref() {
                    let reference = format!("nd:{id}");
                    if let Ok(local) = api.query_with_timeout(
                        "/api/listen/source-info",
                        &[("ref", &reference)],
                        Duration::from_secs(8),
                    ) && let Some(source) = Source::from_value(&local)
                    {
                        sources.push(source);
                    }
                }
                let results = api.query_with_timeout(
                    "/api/search/providers",
                    &[
                        ("q", &query),
                        ("group", "sources"),
                        ("audio_details", "true"),
                    ],
                    Duration::from_secs(35),
                );
                let error = results.as_ref().err().cloned();
                if let Ok(value) = results {
                    sources.extend(
                        value["candidates"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Source::from_value),
                    );
                }
                let lyrics_duration = prefetch.and_then(|lyrics| {
                    lyrics
                        .get()
                        .and_then(|found| found.as_ref().ok())
                        .and_then(|found| found.duration_s)
                });
                let listen_duration =
                    lyrics_duration.or_else(|| details::lastfm_track_duration(&original));
                let _ = tx.send_blocking((sources, listen_duration, error));
            });
            if !launched {
                if let Some(status) = change_status.upgrade() {
                    status.set_text("Поиск недоступен. Откройте вкладку ещё раз.");
                }
                lookup.set(false);
                return;
            }
            let status = change_status.clone();
            let cache = cache.clone();
            let baseline = baseline.clone();
            let updates = updates.clone();
            glib::spawn_future_local(async move {
                let Ok((sources, duration, error)) = rx.recv().await else {
                    return;
                };
                let Some(status) = status.upgrade() else {
                    return;
                };
                if sources.is_empty() {
                    status.set_text(error.as_deref().unwrap_or("Доступные записи не найдены"));
                } else {
                    status.set_visible(false);
                }
                if let Some(duration) = duration {
                    baseline.set(Some(duration));
                }
                cache.borrow_mut().extend(sources);
                updates();
            });
        });

        let weak = Rc::downgrade(self);
        let track = track.clone();
        let status = status.downgrade();
        import.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            let chooser = gtk::FileDialog::builder()
                .title("Добавить аудиофайл")
                .accept_label("Добавить")
                .build();
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Аудиофайлы"));
            for ext in AUDIO_EXTENSIONS {
                filter.add_suffix(ext);
            }
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            chooser.set_filters(Some(&filters));
            let ui = weak.clone();
            let original = track.clone();
            let data = data.clone();
            let render = rows.clone();
            let status = status.clone();
            chooser.open(Some(&u.window), gio::Cancellable::NONE, move |result| {
                let path = result.ok().and_then(|file| file.path());
                let (Some(u), Some(path)) = (ui.upgrade(), path) else {
                    return;
                };
                let ui = ui.clone();
                let original = original.clone();
                let data = data.clone();
                let render = render.clone();
                let status = status.clone();
                let (tx, rx) = async_channel::bounded(1);
                if let Some(status) = status.upgrade() {
                    status.set_text("Проверяем и копируем аудиофайл…");
                    status.set_visible(true);
                }
                let prefix = track_file_prefix(&original);
                if !details::reader_workers().run(move || {
                    let _ = tx.send_blocking(import_local(&path, &prefix));
                }) {
                    u.notice("Импорт аудио сейчас недоступен", true);
                    return;
                }
                glib::spawn_future_local(async move {
                    let (Some(u), Ok(result)) = (ui.upgrade(), rx.recv().await) else {
                        return;
                    };
                    match result {
                        Ok(source) => {
                            if !u.pin_source(
                                &original,
                                pins::Pin {
                                    reference: source.reference.clone(),
                                    provider: "local".into(),
                                    duration_s: source.duration,
                                },
                            ) {
                                if let Some(path) = local_path(&source.reference)
                                    && std::fs::remove_file(&path).is_ok()
                                {
                                    crate::config::record_change(
                                        "DELETE",
                                        &path,
                                        "Could not save local source pin",
                                    );
                                }
                                return;
                            }
                            data.borrow_mut().insert(0, source);
                            render();
                            if let Some(status) = status.upgrade() {
                                status.set_visible(false);
                            }
                        }
                        Err(error) => {
                            if let Some(status) = status.upgrade() {
                                status.set_text(&error);
                            } else {
                                u.notice(&error, true);
                            }
                        }
                    }
                });
            });
        });
        page
    }

    fn render_audio_sources(
        self: &Rc<Self>,
        list: &gtk::Box,
        track: &Track,
        entries: &[Source],
        canonical: Option<f64>,
    ) {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let pin = self.pins.borrow().get(&track.reference).cloned();
        let current = self
            .current
            .borrow()
            .as_ref()
            .is_some_and(|t| t.reference == track.reference);
        let auto = self.source_selection.borrow();
        let automatic = current.then(|| auto["source_ref"].as_str()).flatten();
        let selected = pin.as_ref().map(|pin| pin.reference.as_str()).or(automatic);
        let mut entries: Vec<_> = entries.iter().collect();
        entries.sort_by_key(|s| {
            (
                Some(s.reference.as_str()) != selected,
                !s.device_local,
                !s.downloaded,
            )
        });
        let mut seen = HashSet::new();
        for entry in entries {
            if !seen.insert(entry.reference.as_str()) {
                continue;
            }
            let selected = selected == Some(entry.reference.as_str());
            let row = gtk::Button::new();
            row.add_css_class("source-choice");
            row.set_widget_name(&format!("source-{}", entry.reference));
            row.set_focus_on_click(true);
            if selected {
                row.add_css_class("source-selected");
            }
            let layout = hbox(16);
            layout.append(&symbol(if entry.downloaded {
                "folder-download-symbolic"
            } else if entry.device_local {
                "folder-symbolic"
            } else {
                "audio-volume-high-symbolic"
            }));
            let body = vbox(4);
            body.set_hexpand(true);
            let title = label(&entry.caption(), "track-title");
            title.set_halign(gtk::Align::Start);
            body.append(&title);
            let name = if entry.title.is_empty() {
                &track.title
            } else {
                &entry.title
            };
            let details = label(name, "muted");
            details.set_ellipsize(gtk::pango::EllipsizeMode::End);
            body.append(&details);
            layout.append(&body);
            let stats = label(&entry.facts(), "muted");
            let unknown = entry.tooltip();
            if !unknown.is_empty() {
                stats.set_tooltip_text(Some(&format!("Источник не сообщил: {unknown}")));
            }
            layout.append(&stats);
            let length = hbox(6);
            let duration = entry.duration.map_or_else(|| "—".into(), time_text);
            let length_text = label(&duration, "");
            length_text.set_width_chars(5);
            length.append(&length_text);
            let canonical_length = duration_matches(entry.duration, canonical);
            let check = symbol("object-select-symbolic");
            if canonical_length {
                check.set_tooltip_text(Some("Длительность совпадает с исходной записью"));
            } else {
                check.set_opacity(0.);
                check.set_can_target(false);
                check.set_accessible_role(gtk::AccessibleRole::Presentation);
            }
            length.append(&check);
            layout.append(&length);
            let state = label(
                if selected && pin.is_some() {
                    "Закреплён"
                } else if selected {
                    "Выбран"
                } else {
                    "Закрепить"
                },
                "audio-source-state",
            );
            state.set_width_chars(10);
            layout.append(&state);
            row.set_child(Some(&layout));
            let original = track.clone();
            let value = pins::Pin {
                reference: entry.reference.clone(),
                provider: entry.provider.clone(),
                duration_s: entry.duration,
            };
            let u = Rc::downgrade(self);
            let rows = list.downgrade();
            row.connect_clicked(move |row| {
                let (Some(u), Some(rows)) = (u.upgrade(), rows.upgrade()) else {
                    return;
                };
                if u.pins
                    .borrow()
                    .get(&original.reference)
                    .is_some_and(|pin| pin.reference == value.reference)
                {
                    return;
                }
                if u.pin_source(&original, value.clone()) {
                    let mut child = rows.first_child();
                    while let Some(other) = child {
                        child = other.next_sibling();
                        if let Some(status) = other
                            .first_child()
                            .and_then(|layout| layout.last_child())
                            .and_downcast::<gtk::Label>()
                        {
                            status.set_text("Закрепить");
                        }
                        other.remove_css_class("source-selected");
                    }
                    row.add_css_class("source-selected");
                    state.set_text("Закреплён");
                }
            });
            list.append(&row);
        }
    }
}

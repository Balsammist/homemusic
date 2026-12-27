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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Source {
    reference: String,
    provider: String,
    title: String,
    duration: Option<f64>,
    bitrate: Option<u64>,
    size: Option<f64>,
    size_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_bytes: Option<u64>,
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
            local_bytes: if reference.starts_with(LOCAL_PREFIX) { v["size_bytes"].as_u64() } else { None },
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

    fn quality_tier(&self) -> u8 {
        if matches!(self.format.as_deref(), Some("FLAC" | "WAV" | "ALAC")) {
            return 0;
        }
        let floor = match self.format.as_deref() {
            Some("OPUS") => 128,
            Some("AAC" | "M4A") => 160,
            _ => 192,
        };
        match self.bitrate {
            Some(rate) if rate < floor => 2,
            Some(_) => 0,
            None if self.device_local || self.downloaded => 0,
            None if matches!(self.provider.as_str(), "ytdlp" | "yt_reupload" | "soundcloud") => 2,
            None if self.provider.eq_ignore_ascii_case("hitmoz") => 0,
            None => 1,
        }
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
        if let Some(bitrate) = self.bitrate {
            parts.push(format!("{bitrate} кбит/с"));
        } else if !self.reference.starts_with(LOCAL_PREFIX)
            && let Some((mb, seconds)) = self.size.zip(self.duration)
        {
            let bitrate = (mb * 8000. / seconds).round() as u64;
            parts.push(format!("≈ {bitrate} кбит/с"));
        }
        let estimate = self.bitrate.zip(self.duration).map(|(rate, seconds)| rate as f64 * seconds / 8000.);
        if let Some(bytes) = self.local_bytes {
            let size = match bytes {
                0..1024 => format!("{bytes} Б"),
                1024..1_048_576 => format!("{:.1} КиБ", bytes as f64 / 1024.),
                _ => format!("{:.1} МиБ", bytes as f64 / 1_048_576.),
            };
            parts.push(size);
        } else if let Some(size) = self.size.or(estimate) {
            let prefix = if self.size_estimated || self.size.is_none() { "≈ " } else { "" };
            parts.push(format!("{prefix}{size:.1} МБ"));
        }
        if self.bitrate.is_none() && self.size.is_none() {
            parts.push("Битрейт и размер неизвестны".into());
        }
        parts.join(" · ")
    }

    fn tooltip(&self) -> Option<String> {
        let unknown = [
            self.format.is_none().then_some("формат"),
            self.bitrate.is_none().then_some("точный битрейт"),
            self.size.is_none().then_some("размер"),
            self.duration.is_none().then_some("длительность"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        let size = self.local_bytes.map(|bytes| {
            format!("Размер файла: {bytes} байт ({:.1} МБ)", bytes as f64 / 1_000_000.)
        });
        let unknown = (!unknown.is_empty()).then(|| format!("Источник не сообщил: {unknown}"));
        let lines: Vec<_> = size.into_iter().chain(unknown).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_file_facts_show_size_without_inferring_audio_bitrate_from_it() {
        let mut value = json!({
            "kind": "local", "source_ref": "local-file:test.mp3", "format": "mp3",
            "duration_s": 255.233741, "size_bytes": 10_352_399, "bitrate_kbps": 320.0,
        });
        let measured = Source::from_value(&value).unwrap();
        assert_eq!(measured.facts(), "MP3 · 320 кбит/с · 9.9 МиБ");
        assert_eq!(measured.tooltip().as_deref(), Some("Размер файла: 10352399 байт (10.4 МБ)"));

        value["bitrate_kbps"] = Value::Null;
        let refreshed = Source::from_value(&value).unwrap();
        let mut entries = vec![measured];
        merge_sources(&mut entries, vec![refreshed]);
        assert_eq!(entries[0].facts(), "MP3 · 9.9 МиБ");
    }
}

fn provider_sources(api: &Api, track: &Track, duration: Option<f64>, hitmoz: bool) -> Result<Vec<Source>, String> {
    let query = format!("{} - {}", track.artist, track.title);
    let seconds = duration.map(|value| (value.round().max(1.) as u64).to_string());
    let mut args = vec![("q", query.as_str()), ("group", "sources"), ("picker", "true")];
    if let Some(seconds) = seconds.as_deref() {
        args.push(("duration_s", seconds));
    }
    args.push(if hitmoz { ("provider", "hitmoz") } else { ("without_hitmoz", "true") });
    api.query_with_timeout("/api/search/providers", &args, Duration::from_secs(8))
        .map(|value| candidates(&value))
}

fn candidates(value: &Value) -> Vec<Source> {
    value["candidates"].as_array().into_iter().flatten().filter_map(Source::from_value).take(64).collect()
}

fn merge_sources(entries: &mut Vec<Source>, sources: Vec<Source>) {
    for source in sources {
        if let Some(existing) = entries.iter_mut().find(|r| r.reference == source.reference) {
            if source.reference.starts_with(LOCAL_PREFIX) {
                *existing = source;
                continue;
            }
            existing.bitrate = source.bitrate.or(existing.bitrate);
            existing.duration = source.duration.or(existing.duration);
            existing.format = source.format.or_else(|| existing.format.take());
            if source.size.is_some() && (existing.size.is_none() || !source.size_estimated) {
                existing.size = source.size;
                existing.size_estimated = source.size_estimated;
            }
        } else if entries.len() < 96 || source.reference.starts_with(LOCAL_PREFIX) {
            entries.push(source);
        }
    }
}

fn device_sources(prefix: &str) -> Vec<Source> {
    let mut sources = Vec::new();
    if let Ok(files) = std::fs::read_dir(local_directory()) {
        for file in files.flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(prefix)
                && let Ok(v) = resolve_local(&format!("{LOCAL_PREFIX}{name}"))
                && let Some(local) = Source::from_value(&v)
            {
                sources.push(local);
            }
        }
    }
    sources
}

fn library_sources(api: &Api, track_ref: &str, library_ref: Option<String>, pinned_ref: Option<String>) -> Vec<Source> {
    let mut sources = Vec::new();
    for reference in library_ref.iter().chain(pinned_ref.iter().filter(|r| {
        !r.starts_with(LOCAL_PREFIX) && Some(*r) != library_ref.as_ref()
    })) {
        let endpoint = if reference.starts_with("nd:") {
            "/api/listen/source-info"
        } else {
            "/api/listen"
        };
        if let Ok(local) = api.query_with_timeout(endpoint,
            &[("ref", reference)], Duration::from_secs(3))
            && let Some(source) = Source::from_value(&local)
        {
            sources.push(source);
        }
    }
    if !track_ref.is_empty()
        && let Ok(saved) = api.query_with_timeout("/api/downloads",
            &[("track_ref", track_ref), ("status", "done"), ("limit", "12")],
            Duration::from_secs(2))
    {
        for id in saved.as_array().into_iter().flatten().filter_map(|row| row["nd_song_id"].as_str()) {
            let reference = format!("nd:{id}");
            if !sources.iter().any(|source| source.reference == reference)
                && let Ok(value) = api.query_with_timeout("/api/listen/source-info",
                    &[("ref", &reference)], Duration::from_secs(3))
                && let Some(source) = Source::from_value(&value)
            {
                sources.push(source);
            }
        }
    }
    sources
}

pub(super) fn warm_sources(store: &super::metadata_disk::Store, api: &Api, track: &Track) -> bool {
    let key = super::metadata_disk::track_key(track, "sources");
    let mut old = store.read::<Vec<Source>>(&key).unwrap_or_default();
    old.retain(|source| !source.reference.starts_with(LOCAL_PREFIX));
    let mut entries = vec![];
    let mut refresh_complete = true;
    for hitmoz in [true, false] {
        match provider_sources(api, track, track.duration_s, hitmoz) {
            Ok(sources) => merge_sources(&mut entries, sources),
            Err(_) => refresh_complete = false,
        }
    }
    let library_ref = track.nd_song_id.as_deref().map(|id| format!("nd:{id}"))
        .or_else(|| track.reference.starts_with("nd:").then(|| track.reference.clone()));
    let local = library_sources(api, &track.reference, library_ref, track.playback_ref.clone());
    merge_sources(&mut entries, local);
    let mut available = old;
    if refresh_complete && !entries.is_empty() {
        available.retain(|old| entries.iter().any(|entry| entry.reference == old.reference));
    }
    merge_sources(&mut available, entries);
    !available.is_empty() && store.write(&key, &available)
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

fn probe_audio_packets(path: &Path) -> Option<(u64, Option<f64>)> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let mut child = Command::new("ffprobe")
        .args([
            "-v", "error", "-select_streams", "a:0", "-show_entries",
            "packet=size,duration_time", "-of", "compact=p=0", "-i",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = 0u64;
    let mut seconds = 0.;
    let mut missing_duration = false;
    let stdout = child.stdout.take().expect("ffprobe stdout is piped");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    while let Ok(1..) = reader.read_line(&mut line) {
        let mut size = None;
        let mut duration = None;
        for field in line.trim_end().split('|') {
            if let Some(value) = field.strip_prefix("size=") {
                size = value.parse::<u64>().ok();
            } else if let Some(value) = field.strip_prefix("duration_time=") {
                duration = value.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.);
            }
        }
        if let Some(size) = size {
            bytes = bytes.saturating_add(size);
            if let Some(duration) = duration {
                seconds += duration;
            } else {
                missing_duration = true;
            }
        }
        line.clear();
    }
    drop(reader);
    (child.wait().ok()?.success() && bytes > 0)
        .then_some((bytes, (!missing_duration && seconds > 0.).then_some(seconds)))
}

fn probe_local(path: &Path) -> Result<Value, String> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=format_name,duration:stream=codec_name,duration,bit_rate",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .map_err(|error| format!("Не удалось проверить аудио через ffprobe: {error}"))?;
    let result: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Не удалось прочитать параметры аудиофайла".to_string())?;
    let stream = &result["streams"][0];
    let codec = stream["codec_name"].as_str();
    if !output.status.success() || codec.is_none() {
        return Err("В выбранном файле нет доступной звуковой дорожки".into());
    }
    let file = std::fs::metadata(path).map_err(|error| error.to_string())?;
    let format = result["format"]["format_name"].as_str().and_then(|names| {
        let extension = path.extension();
        if names.starts_with("mov,") && extension.is_some_and(|ext| ext.eq_ignore_ascii_case("m4a")) {
            Some("m4a")
        } else if names == "matroska,webm" && extension.is_some_and(|ext| ext.eq_ignore_ascii_case("webm")) {
            Some("webm")
        } else {
            names.split(',').next()
        }
    });
    let audio_duration = duration(&stream["duration"]);
    let audio_bitrate = positive_number(&stream["bit_rate"]);
    let packets = if audio_duration.is_none() || audio_bitrate.is_none() {
        probe_audio_packets(path)
    } else {
        None
    };
    let packet_duration = packets.and_then(|(_, seconds)| seconds);
    let bitrate = audio_bitrate.or_else(|| {
        let (bytes, _) = packets?;
        Some(bytes as f64 * 8. / packet_duration.or(audio_duration)?)
    });
    Ok(json!({
        "kind": "local", "provider": "local",
        "duration_s": audio_duration.or(packet_duration).or_else(|| duration(&result["format"]["duration"])),
        "codec": codec, "format": format, "bitrate_kbps": bitrate.map(|bits| bits / 1000.),
        "size_bytes": file.len()
    }))
}

pub(super) fn resolve_local(reference: &str) -> Result<Value, String> {
    let path = local_path(reference).ok_or("Недопустимый идентификатор аудиофайла")?;
    let mut source = probe_local(&path)?;
    source["source_ref"] = json!(reference);
    source["local_path"] = json!(path.to_str().ok_or("Не удалось прочитать путь к аудиофайлу")?);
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
    let reference = format!("{LOCAL_PREFIX}{prefix}{}.{ext}", unique());
    let managed = local_path(&reference).ok_or("Не удалось создать имя для аудиофайла")?;
    let directory = local_directory();
    if !directory.exists() {
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        crate::config::record_change("CREATE", &directory, "HomeMusic local audio sources");
    }
    let partial = managed.with_extension(format!("partial.{ext}"));
    let result = (|| -> Result<Value, String> {
        std::fs::copy(path, &partial).map_err(|error| error.to_string())?;
        crate::config::record_change("CREATE", &partial, "HomeMusic local audio import");
        let source = probe_local(&partial)?;
        std::fs::rename(&partial, &managed).map_err(|error| error.to_string())?;
        crate::config::record_change("MOVE", &partial, "HomeMusic local audio import committed");
        crate::config::record_change("CREATE", &managed, "HomeMusic local audio source");
        Ok(source)
    })();
    let mut source = match result {
        Ok(source) => source,
        Err(error) => {
            if std::fs::remove_file(&partial).is_ok() {
                crate::config::record_change("DELETE", &partial, "Failed local audio import");
            }
            return Err(format!("Не удалось сохранить аудиофайл: {error}"));
        }
    };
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
        Some("queued" | "awaiting_access" | "searching" | "downloading" | "tagging" | "importing")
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

    pub(super) fn offer_imported_source(self: &Rc<Self>, reference: &str, download: &Value) {
        let Some(song) = download["nd_song_id"].as_str().filter(|_| download["status"] == "done"
            && download["track_ref"] == reference) else { return };
        let explicit = self.current.borrow().as_ref().is_none_or(|track| {
            track.vocal_language_ref.is_some() || track.reference.starts_with("file:")
        });
        if explicit || self.pins.borrow().contains_key(reference) || self.resolving_pause.get().is_some()
            || self.player.flag("idle-active") {
            return;
        }
        let target = format!("nd:{song}");
        let generation = self.resolve.get();
        let selection = self.source_selection.borrow();
        if selection["source_ref"] == target || (selection["kind"] == "library" && selection["format"] == "flac") {
            return;
        }
        let require_flac = selection["kind"] == "library";
        if self.source_upgrade.borrow().as_ref() == Some(&(generation, target.clone())) {
            return;
        }
        self.source_upgrade.replace(Some((generation, target.clone())));
        let reference = reference.to_owned();
        let api = self.api.clone();
        let (send, receive) = async_channel::bounded(1);
        let source_key = target.clone();
        if !self.enrichment.run(move || {
            let result = api.query_with_timeout("/api/listen/source-info", &[("ref", &source_key)], Duration::from_secs(5));
            let _ = send.send_blocking(result);
        }) {
            self.source_upgrade.take();
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let response = receive.recv().await;
            let Some(ui) = weak.upgrade() else { return };
            let still_current = move |ui: &Ui| {
                ui.resolve.get() == generation && !ui.pins.borrow().contains_key(&reference)
                    && !ui.player.flag("idle-active")
            };
            let Ok(Ok(value)) = response else { return };
            if !still_current(&ui) || value["source_ref"] != target || value["kind"] != "library"
                || (require_flac && value["format"] != "flac")
                || !matches!(value["format"].as_str(), Some("flac" | "mp3")) {
                return;
            }
            let Some(path) = value["stream_url"].as_str() else { return };
            let Ok(player) = Player::new() else { return };
            if !player.load(&format!("{}{path}", ui.api.base), &ui.api.cookie(), true, 1) {
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut staged = Some(player);
            let mut aligned = None;
            let weak = Rc::downgrade(&ui);
            glib::timeout_add_local(Duration::from_millis(40), move || {
                let Some(ui) = weak.upgrade() else { return glib::ControlFlow::Break };
                let player = staged.as_ref().unwrap();
                if !still_current(&ui) || player.take_failure() || Instant::now() >= deadline {
                    return glib::ControlFlow::Break;
                }
                if !player.ready() { return glib::ControlFlow::Continue; }
                let Some(now) = ui.player.position() else { return glib::ControlFlow::Continue };
                if aligned.is_some_and(|position: f64| (position - now).abs() <= 0.30)
                    && player.position().is_some_and(|position| (position - now).abs() <= 0.35)
                {
                    let paused = ui.player.flag("pause");
                    ui.player.replace_prepared(staged.take().unwrap(), paused);
                    // Preserve the canonical recording and the current listening event.
                    // Queue restoration uses this exact local file on the same entry.
                    let update = |track: &mut Track| {
                        track.playback_ref = Some(target.clone());
                        if track.wave_playback_ref.is_some() {
                            track.wave_playback_ref = Some(target.clone());
                        }
                    };
                    if let Some(track) = ui.current.borrow_mut().as_mut() { update(track); }
                    if let Some(track) = ui.queue.borrow_mut().get_mut(ui.index.get()) { update(track); }
                    ui.receive_audio_source(&value);
                    ui.update_play_control();
                    ui.show_timeline();
                    ui.save_playback();
                    return glib::ControlFlow::Break;
                }
                if aligned.is_none_or(|position: f64| (position - now).abs() > 0.30) {
                    if !player.command(&["seek", &now.to_string()]) { return glib::ControlFlow::Break; }
                    aligned = Some(now);
                }
                glib::ControlFlow::Continue
            });
        });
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
        page.set_vexpand(true);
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

        let flac_row = hbox(4);
        flac_row.set_visible(false);
        let download_flac = gtk::Button::new();
        download_flac.set_hexpand(true);
        flac_row.append(&download_flac);
        let check_flac = button("Проверить", None, "tonal");
        check_flac.set_tooltip_text(Some("Доступность и параметры FLAC до скачивания"));
        check_flac.set_widget_name("source-flac-preview");
        flac_row.append(&check_flac);
        let connect_flac = button("Подключить RuTracker", None, "tonal");
        connect_flac.set_visible(false);
        let weak = Rc::downgrade(self);
        connect_flac.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.download_preferences();
            }
        });
        flac_row.append(&connect_flac);
        let payload = json!({"reference": track.reference, "artist": track.artist,
                             "title": track.title, "album": track.album_title,
                             "duration_s": track.duration_s.filter(|value| *value > 0.)});
        download_flac.add_css_class("tonal");
        download_flac.add_css_class("source-choice");
        download_flac.add_css_class("source-flac-status");
        download_flac.set_widget_name("source-download-flac");
        let flac_content = vbox(5);
        let flac_action = hbox(8);
        flac_action.set_halign(gtk::Align::Center);
        let icon = symbol("folder-download-symbolic");
        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);
        flac_action.append(&icon);
        flac_action.append(&spinner);
        let flac_title = label("Скачать FLAC", "");
        flac_title.set_widget_name("source-flac-state");
        flac_title.set_wrap(true);
        flac_action.append(&flac_title);
        flac_content.append(&flac_action);
        let source_details = label("", "muted");
        source_details.set_widget_name("source-flac-details");
        source_details.set_wrap(true);
        source_details.set_visible(false);
        flac_content.append(&source_details);
        let bar = gtk::ProgressBar::new();
        bar.set_visible(false);
        flac_content.append(&bar);
        download_flac.set_child(Some(&flac_content));

        let render_flac = Rc::new({
            let button = download_flac.downgrade();
            let check = check_flac.downgrade();
            let u = Rc::downgrade(self);
            move |item: &Value| {
                let (Some(button), Some(u)) = (button.upgrade(), u.upgrade()) else { return };
                let active = downloads::active(item);
                let previewing = item["previewing"] == true;
                if let Some(check) = check.upgrade() {
                    check.set_sensitive(!active && !previewing);
                }
                let determinate = active && item["torrent"]["phase"] == "transfer"
                    && item["torrent"]["received_bytes"].as_u64().unwrap_or_default() > 0;
                let animated = (active || previewing) && item["status"] != "awaiting_access"
                    && !determinate && motion::enabled(u.motion_mode.get());
                spinner.set_spinning(animated);
                spinner.set_visible(animated);
                icon.set_visible(!animated);
                let fraction = item["progress"].as_f64().unwrap_or_default().clamp(0., 1.);
                if determinate {
                    bar.set_visible(true);
                    motion::fill_progress(&bar, fraction, u.motion_mode.get());
                } else {
                    bar.set_visible(false);
                    bar.set_fraction(0.);
                }
                button.set_sensitive(!active && !previewing && item["status"] != "done");
                let title = match item["status"].as_str() {
                    _ if previewing => "Проверяем раздачу FLAC…".into(),
                    _ if item["ready_to_confirm"] == true => "Подтвердить скачивание FLAC".into(),
                    Some("done") => "FLAC скачан".into(),
                    Some("awaiting_access") => "Ожидает доступа".into(),
                    Some("queued" | "searching" | "downloading" | "tagging" | "importing") => downloads::description(item),
                    Some("failed" | "needs_review" | "cancelled") => "Повторить загрузку FLAC".into(),
                    _ => "Скачать FLAC".into(),
                };
                flac_title.set_text(&title);
                let source = &item["torrent"]["candidate"];
                let mut facts = Vec::new();
                if let Some(error) = item["error"].as_str() {
                    facts.push(downloads::failure_summary(error).to_owned());
                }
                if source.is_object() {
                    facts.push(downloads::torrent_source(source));
                    if let Some(release) = source["release"].as_str() {
                        facts.push(release.to_owned());
                    }
                }
                source_details.set_text(&facts.join(" · "));
                source_details.set_visible(!facts.is_empty());
                let tooltip = downloads::details(item)
                    .or_else(|| source["release"].as_str().map(str::to_owned));
                button.set_tooltip_text(tooltip.as_deref());
            }
        });
        let data = Rc::new(RefCell::new(Vec::<Source>::new()));
        let canonical = track.duration_s.filter(|n| *n > 0.);
        let weak = Rc::downgrade(self);
        let original = track.clone();
        let rows = Rc::new({
            let flac_row = flac_row.clone();
            let data = data.clone();
            let list = list.downgrade();
            let rendered = RefCell::new(HashMap::new());
            move || {
                let (Some(u), Some(list)) = (weak.upgrade(), list.upgrade()) else {
                    return;
                };
                u.render_audio_sources(&list, &flac_row, &original, &data, canonical, &mut rendered.borrow_mut());
            }
        });
        let selection = Rc::new(RefCell::new(None::<String>));
        let generation = Rc::new(Cell::new(0_u64));
        let poll_flac = Rc::new({
            let u = Rc::downgrade(self);
            let page = page.downgrade();
            let reference = track.reference.clone();
            let render = render_flac.clone();
            let generation = generation.clone();
            let data = data.clone();
            let rows = rows.clone();
            move |mut id: Option<u64>| {
                let (Some(u), Some(widget)) = (u.upgrade(), page.upgrade()) else { return };
                let current = generation.get().wrapping_add(1);
                generation.set(current);
                let generation = generation.clone();
                let page = widget.downgrade();
                let render = render.clone();
                let reference = reference.clone();
                let u = Rc::downgrade(&u);
                let data = data.clone();
                let rows = rows.clone();
                glib::spawn_future_local(async move {
                    let mut failures = 0;
                    while generation.get() == current && page.upgrade().is_some_and(|p| p.is_mapped()) {
                        let Some(u) = u.upgrade() else { return };
                        let api = u.api.clone();
                        let reference = reference.clone();
                        let (send, receive) = async_channel::bounded(1);
                        if !u.net.run(move || {
                            let result = if let Some(id) = id {
                                api.get_with_timeout(&format!("/api/downloads/{id}"), Duration::from_secs(5))
                            } else {
                                api.query_with_timeout("/api/downloads",
                                    &[("track_ref", &reference), ("torrent_codec", "flac"), ("limit", "3")],
                                    Duration::from_secs(5))
                                    .map(|value| {
                                        let rows = value.as_array().into_iter().flatten()
                                            .filter(|item| item["provider"] == "rutracker" && item["torrent_codec"] != "mp3");
                                        rows.clone().find(|item| downloads::active(item))
                                            .or_else(|| rows.into_iter().next()).cloned().unwrap_or(Value::Null)
                                    })
                            };
                            let source = result.as_ref().ok().filter(|item| item["status"] == "done")
                                .and_then(|item| item["nd_song_id"].as_str())
                                .and_then(|id| api.query_with_timeout("/api/listen/source-info",
                                    &[("ref", &format!("nd:{id}"))], Duration::from_secs(3)).ok())
                                .and_then(|row| Source::from_value(&row));
                            let _ = send.send_blocking((result, source));
                        }) {
                            return;
                        }
                        let result = receive.recv().await;
                        if generation.get() != current {
                            return;
                        }
                        match result {
                            Ok((Ok(item), source)) => {
                                if let Some(source) = source {
                                    let mut records = data.borrow_mut();
                                    records.retain(|entry| entry.reference != source.reference);
                                    records.push(source);
                                    drop(records);
                                    rows();
                                }
                                failures = 0;
                                id = item["id"].as_u64().or(id);
                                render(&item);
                                if !downloads::active(&item) {
                                    return;
                                }
                            }
                            _ => {
                                failures += 1;
                                if failures == 3 {
                                    if id.is_some() {
                                        render(&json!({"error": "Не удалось обновить состояние задачи Hub."}));
                                    }
                                    return;
                                }
                            }
                        }
                        glib::timeout_future(Duration::from_secs(2)).await;
                    }
                });
            }
        });
        let on_map = poll_flac.clone();
        let u = Rc::downgrade(self);
        let action = flac_row.downgrade();
        page.connect_map(move |_| {
            let Some(u) = u.upgrade() else { return };
            if let Some(action) = action.upgrade() { action.set_visible(false); }
            let api = u.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if details::reader_workers().run(move || {
                let _ = send.send_blocking(api.rutracker_availability());
            }) {
                let action = action.clone();
                let on_map = on_map.clone();
                let connect_flac = connect_flac.clone();
                glib::spawn_future_local(async move {
                    if let (Ok(Ok(value)), Some(action)) = (receive.recv().await, action.upgrade())
                        && value["can_queue_flac"].as_bool().or(value["enabled"].as_bool()) == Some(true)
                    {
                        action.set_visible(true);
                        let access = value["access"].as_str();
                        connect_flac.set_label(if access == Some("connect") {
                            "Подключить RuTracker"
                        } else {
                            "Настройки RuTracker"
                        });
                        connect_flac.set_visible(value["manage_account"] == true
                            && matches!(access, Some("connect" | "challenge" | "reauth")));
                        on_map(None);
                    }
                });
            }
        });

        let lookup_plan = Rc::new({
            let u = Rc::downgrade(self);
            let payload = payload.clone();
            let render = render_flac.clone();
            let selection = selection.clone();
            let generation = generation.clone();
            move || {
                let Some(u) = u.upgrade() else { return };
                let api = u.api.clone();
                let request = json!({"tracks": [payload], "title": payload["title"]});
                let (send, receive) = async_channel::bounded(1);
                if !details::reader_workers().run(move || {
                    let result = api.post_with_status("/api/downloads/rutracker/plan", request, Duration::from_secs(90));
                    let _ = send.send_blocking(result);
                }) {
                    render(&json!({"error": "Поиск раздач занят."}));
                    return;
                }
                let revision = generation.get().wrapping_add(1);
                generation.set(revision);
                let generation = generation.clone();
                selection.replace(None);
                render(&json!({"previewing": true}));
                let render = render.clone();
                let selection = selection.clone();
                glib::spawn_future_local(async move {
                    let result = receive.recv().await;
                    if generation.get() != revision { return; }
                    match result {
                        Ok(Ok(plan)) if plan["selection"].is_string() => {
                            selection.replace(plan["selection"].as_str().map(str::to_owned));
                            render(&json!({"ready_to_confirm": true,
                                "torrent": {"candidate": plan["groups"][0]["tracks"][0]["source"]}}));
                        }
                        Ok(Ok(plan)) => render(&json!({"error": plan["groups"][0]["error"].as_str()
                            .unwrap_or("Подходящая раздача не найдена.")})),
                        Ok(Err((_, message))) => render(&json!({"error": message})),
                        Err(_) => render(&json!({"error": "Hub не вернул сведения о раздаче."})),
                    }
                });
            }
        });
        let check_plan = lookup_plan.clone();
        check_flac.connect_clicked(move |_| check_plan());

        let u = Rc::downgrade(self);
        download_flac.connect_clicked(move |_| {
            let Some(u) = u.upgrade() else { return };
            let (endpoint, body) = match selection.borrow_mut().take() {
                Some(token) => ("/api/downloads/rutracker/confirm", json!({"selection": token})),
                None => ("/api/downloads/rutracker/auto", payload.clone()),
            };
            let api = u.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if !u.net.run(move || {
                let result = api.post_with_status(endpoint, body, Duration::from_secs(8))
                    .map_err(|(_, message)| message);
                let _ = send.send_blocking(result);
            }) {
                render_flac(&json!({"error": "Очередь Hub занята."}));
                return;
            }
            render_flac(&json!({"status": "queued"}));
            let render = render_flac.clone();
            let poll = poll_flac.clone();
            glib::spawn_future_local(async move {
                match receive.recv().await {
                    Ok(Ok(item)) if item["item_id"].is_u64() => poll(item["item_id"].as_u64()),
                    Ok(Err(message)) => render(&json!({"error": message})),
                    _ => render(&json!({"error": "Hub не принял загрузку FLAC."})),
                }
            });
        });

        let lookup = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(self);
        let original = track.clone();
        let updates = rows.clone();
        let change_status = status.downgrade();
        let cache = data.clone();
        page.connect_map(move |_| {
            let Some(u) = weak.upgrade() else { return };
            if lookup.replace(true) {
                updates();
                return;
            }
            let current_source = u.current.borrow().as_ref().filter(|t| t.reference == original.reference)
                .and_then(|_| Source::from_value(&u.source_selection.borrow()));
            if let Some(source) = &current_source {
                cache.borrow_mut().push(source.clone());
            }
            updates();

            // Publish each completed group. A slow metadata probe or fallback provider
            // should not delay Hitmoz, the current source, or the download action.
            let (tx, rx) = async_channel::bounded(3);
            for hitmoz in [true, false] {
                let tx = tx.clone();
                let api = u.api.clone();
                let track = original.clone();
                details::reader_workers().run(move || {
                    if tx.is_closed() { return; }
                    let result = provider_sources(&api, &track, canonical, hitmoz);
                    let refs = result.as_ref().map(|rows| {
                        rows.iter().filter(|row| row.bitrate.is_none() || row.size.is_none())
                            .take(32).map(|row| row.reference.clone()).collect::<Vec<_>>()
                    }).unwrap_or_default();
                    if tx.send_blocking(result).is_ok() && !refs.is_empty()
                        && let Ok(details) = api.post_with_status("/api/search/provider-details",
                            json!({"refs": refs}), Duration::from_secs(13))
                    {
                        let _ = tx.send_blocking(Ok(candidates(&details)));
                    }
                });
            }

            let api = u.api.clone();
            let library_ref = original.nd_song_id.as_deref().map(|id| format!("nd:{id}"));
            let track_ref = original.reference.clone();
            let pinned_ref = u.pins.borrow().get(&original.reference).map(|p| p.reference.clone());
            let prefix = track_file_prefix(&original);
            details::reader_workers().run(move || {
                if !tx.is_closed() && tx.send_blocking(Ok(device_sources(&prefix))).is_ok() {
                    let sources = library_sources(&api, &track_ref, library_ref, pinned_ref);
                    let _ = tx.send_blocking(Ok(sources));
                }
            });

            let status = change_status.clone();
            let cache = cache.clone();
            let updates = updates.clone();
            let store = super::metadata_disk::Store::new(&u.api);
            let key = super::metadata_disk::track_key(&original, "sources");
            let (cached_tx, cached_rx) = async_channel::bounded(1);
            let disk_store = store.clone();
            let disk_key = key.clone();
            super::metadata_disk::disk().run(move || {
                let _ = cached_tx.send_blocking(disk_store.and_then(|store| store.read::<Vec<Source>>(&disk_key)));
            });
            glib::spawn_future_local(async move {
                let mut error = None;
                if let Ok(Some(mut entries)) = cached_rx.recv().await
                    && status.upgrade().is_some()
                {
                    entries.retain(|source: &Source| !source.reference.starts_with(LOCAL_PREFIX));
                    merge_sources(&mut cache.borrow_mut(), entries);
                    updates();
                    if let Some(status) = status.upgrade() {
                        status.set_visible(false);
                    }
                }
                let mut fresh = current_source.into_iter().collect::<Vec<_>>();
                while let Ok(batch) = rx.recv().await {
                    match batch {
                        Ok(sources) => {
                            merge_sources(&mut fresh, sources.clone());
                            if status.upgrade().is_some() {
                                merge_sources(&mut cache.borrow_mut(), sources);
                                updates();
                            }
                        }
                        Err(message) => error = Some(message),
                    }
                }
                if !fresh.is_empty() {
                    fresh.retain(|source| !source.reference.starts_with(LOCAL_PREFIX));
                    if error.is_none() && status.upgrade().is_some() {
                        cache.borrow_mut().retain(|source| source.reference.starts_with(LOCAL_PREFIX));
                        merge_sources(&mut cache.borrow_mut(), fresh.clone());
                        updates();
                    } else {
                        fresh = cache.borrow().clone();
                        fresh.retain(|source| !source.reference.starts_with(LOCAL_PREFIX));
                    }
                    if let Some(store) = store {
                        super::metadata_disk::disk().run(move || { store.write(&key, &fresh); });
                    }
                }
                if let Some(status) = status.upgrade() {
                    if cache.borrow().is_empty() {
                        status.set_text(error.as_deref().unwrap_or("Доступные записи не найдены"));
                    } else {
                        status.set_visible(false);
                    }
                }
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
        download_flac: &gtk::Box,
        track: &Track,
        data: &Rc<RefCell<Vec<Source>>>,
        canonical: Option<f64>,
        rendered: &mut HashMap<String, Source>,
    ) {
        let mut previous = HashMap::new();
        let mut child = list.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Ok(button) = widget.downcast::<gtk::Button>() {
                previous.insert(button.widget_name(), button);
            }
        }
        let entries = data.borrow();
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
                s.quality_tier(),
                !s.device_local,
                !s.downloaded,
                !s.provider.eq_ignore_ascii_case("hitmoz"),
                std::cmp::Reverse(s.bitrate.unwrap_or_default()),
            )
        });
        let mut seen = HashSet::new();
        let mut sibling = None::<gtk::Widget>;
        for entry in entries {
            if !seen.insert(entry.reference.as_str()) {
                continue;
            }
            let selected = selected == Some(entry.reference.as_str());
            let name = format!("source-{}", entry.reference);
            let existing = previous.remove(name.as_str());
            let is_new = existing.is_none();
            let row = existing.unwrap_or_else(gtk::Button::new);
            row.add_css_class("source-choice");
            row.set_widget_name(&name);
            row.set_focus_on_click(true);
            if selected { row.add_css_class("source-selected"); }
            else { row.remove_css_class("source-selected"); }
            let choice = if selected && pin.is_some() { "Закреплён" }
                else if selected { "Выбран" } else { "Закрепить" };
            if is_new || rendered.get(&entry.reference) != Some(entry) {
                rendered.insert(entry.reference.clone(), entry.clone());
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
                stats.set_widget_name(&format!("source-facts-{}", entry.reference));
                stats.set_tooltip_text(entry.tooltip().as_deref());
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
                let state = label(choice, "audio-source-state");
                state.set_width_chars(10);
                layout.append(&state);
                row.set_child(Some(&layout));
            } else if let Some(state) = row.child().and_then(|layout| layout.last_child()).and_downcast::<gtk::Label>() {
                state.set_text(choice);
            }
            if is_new {
                let original = track.clone();
                let reference = entry.reference.clone();
                let data = Rc::downgrade(data);
                let u = Rc::downgrade(self);
                let rows = list.downgrade();
                row.connect_clicked(move |row| {
                    let (Some(u), Some(rows), Some(data)) = (u.upgrade(), rows.upgrade(), data.upgrade()) else { return };
                    let entries = data.borrow();
                    let Some(entry) = entries.iter().find(|entry| entry.reference == reference) else { return };
                    let value = pins::Pin {
                        reference: reference.clone(),
                        provider: entry.provider.clone(),
                        duration_s: entry.duration,
                    };
                    if u.pins.borrow().get(&original.reference).is_some_and(|pin| pin.reference == reference) {
                        return;
                    }
                    if u.pin_source(&original, value) {
                        let mut child = rows.first_child();
                        while let Some(other) = child {
                            child = other.next_sibling();
                            if let Some(status) = other.downcast_ref::<gtk::Button>()
                                .and_then(gtk::Button::child).and_then(|layout| layout.last_child())
                                .and_downcast::<gtk::Label>() {
                                status.set_text(if other == *row { "Закреплён" } else { "Закрепить" });
                            }
                            if other == *row { other.add_css_class("source-selected"); }
                            else { other.remove_css_class("source-selected"); }
                        }
                    }
                });
                list.insert_child_after(&row, sibling.as_ref());
            } else {
                list.reorder_child_after(&row, sibling.as_ref());
            }
            sibling = Some(row.upcast());
            if seen.len() == 1 {
                if download_flac.parent().is_some() {
                    list.reorder_child_after(download_flac, sibling.as_ref());
                } else {
                    list.insert_child_after(download_flac, sibling.as_ref());
                }
                sibling = Some(download_flac.clone().upcast());
            }
        }
        for (_, obsolete) in previous {
            list.remove(&obsolete);
        }
        rendered.retain(|reference, _| seen.contains(reference.as_str()));
        if seen.is_empty() && download_flac.parent().is_none() {
            list.append(download_flac);
        }
    }
}

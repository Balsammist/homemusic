//! Network adapters for lyrics. All requests use the desktop's external proxy agent.
use super::details::{LyricLine, LyricWord, Lyrics, parse_lrc};
use crate::api::Track;
use serde_json::Value;
use std::time::Duration;

pub(super) const PROVIDERS: &[(&str, &str, &str)] = &[
    ("LRCLIB", "https://lrclib.net", "lyrics_lrclib"),
    ("lrc.red", "https://lrc.red", "lyrics_lrcred"),
    ("KuGou", "https://www.kugou.com", "lyrics_kugou"),
    ("SimpMusic", "https://simpmusic.org", "lyrics_simpmusic"),
    ("BetterLyrics", "https://better-lyrics.boidu.dev", "lyrics_betterlyrics"),
    ("Unison", "https://unison.boidu.dev", "lyrics_unison"),
];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Match {
    pub(super) lyrics: Lyrics,
    pub(super) source: Option<Source>,
    pub(super) duration_s: Option<f64>,
    pub(super) raw_ttml: Option<String>,
}

#[derive(Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) struct Source {
    pub(super) provider: usize,
    track_url: Option<String>,
}

impl Source {
    pub(super) fn name(&self) -> Option<&'static str> {
        PROVIDERS.get(self.provider).map(|(name, _, _)| *name)
    }

    pub(super) fn link(&self) -> Option<&str> {
        let &(_, homepage, _) = PROVIDERS.get(self.provider)?;
        let origin = if self.provider == 3 {
            "https://api-lyrics.simpmusic.org"
        } else {
            homepage
        };
        self.track_url.as_deref().filter(|url| {
            url.strip_prefix(origin).is_some_and(|path| path.starts_with('/') && path.len() > 1)
        })
    }

}

impl Match {
    pub(super) fn local(lyrics: Lyrics) -> Self {
        Self {
            lyrics,
            source: None,
            duration_s: None,
            raw_ttml: None,
        }
    }

    fn online(lyrics: Lyrics, provider: usize, track_url: Option<String>) -> Self {
        Self {
            lyrics,
            source: Some(Source { provider, track_url }),
            duration_s: None,
            raw_ttml: None,
        }
    }

    fn fits_duration(&self, track: &Track) -> bool {
        let Some(duration) = track.duration_s.filter(|s| s.is_finite() && *s > 0.) else {
            return true;
        };
        if self.duration_s.is_some_and(|declared| (duration - declared).abs() > 8.) {
            return false;
        }
        match &self.lyrics {
            Lyrics::Synced(lines) => lines.iter().rev().find(|line| !line.words.trim().is_empty())
                .is_none_or(|last| last.seconds <= duration + 6.),
            _ => true,
        }
    }
}

pub(super) fn lookup(
    agent: &ureq::Agent,
    track: &Track,
    prefs: &Value,
    mut on_improved: impl FnMut(&Match),
) -> Result<Match, String> {
    let prefer_words = prefs["lyrics_prefer_words"].as_bool().unwrap_or(true);
    let mut order = provider_order(prefs);
    if order.is_empty() {
        return Err("Включите хотя бы один источник текста в настройках.".into());
    }
    // SimpMusic cannot search by artist/title. A skipped adapter is not a successful lookup.
    if youtube_id(track).is_none() {
        order.retain(|&provider| provider != 3);
        if order.is_empty() {
            return Err("Для SimpMusic нужен идентификатор YouTube. Включите другой источник текста.".into());
        }
    }
    let mut best = None;
    let mut succeeded = false;
    let mut accept = |index, result: Result<Option<Match>, ()>| {
        if let Ok(result) = result {
            succeeded = true;
            if let Some(found) = result {
                let score = (timing_quality(&found.lyrics, prefer_words), std::cmp::Reverse(index));
                if score.0 != 0 && best.as_ref().is_none_or(|(current, _)| score > *current) {
                    on_improved(&found);
                    best = Some((score, found));
                }
            }
        }
    };
    if prefer_words {
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            for (index, provider) in order.into_iter().enumerate() {
                let send = send.clone();
                scope.spawn(move || {
                    let result = from_provider(agent, track, provider);
                    let _ = send.send((index, result));
                });
            }
            drop(send);
            for (index, result) in receive {
                accept(index, result);
            }
        });
    } else {
        for (index, provider) in order.into_iter().enumerate() {
            let result = from_provider(agent, track, provider);
            let synced = matches!(&result, Ok(Some(found)) if matches!(found.lyrics, Lyrics::Synced(_)));
            accept(index, result);
            if synced {
                break;
            }
        }
    }
    if let Some((_, found)) = best {
        Ok(found)
    } else if succeeded {
        Ok(Match::local(Lyrics::Notice(
            "Текст не найден во включённых источниках.".into(),
        )))
    } else {
        Err("Источники текста недоступны. Проверьте соединение и прокси.".into())
    }
}

// Keep disabled providers in the saved order so they regain their position on enable.
// Store stable settings keys, not the indices used by the legacy first-source option.
pub(super) fn configured_order(prefs: &Value) -> Vec<usize> {
    let mut order = Vec::with_capacity(PROVIDERS.len());
    if let Some(keys) = prefs["lyrics_provider_order"].as_array() {
        for key in keys.iter().filter_map(Value::as_str) {
            if let Some(index) = PROVIDERS.iter().position(|provider| provider.2 == key)
                && !order.contains(&index)
            {
                order.push(index);
            }
        }
    }
    if order.is_empty()
        && let Some(first) = prefs["lyrics_provider_first"].as_u64()
        && first < PROVIDERS.len() as u64
    {
        order.push(first as usize);
    }
    for index in 0..PROVIDERS.len() {
        if !order.contains(&index) {
            order.push(index);
        }
    }
    order
}

fn provider_order(prefs: &Value) -> Vec<usize> {
    configured_order(prefs).into_iter()
        .filter(|&i| prefs[PROVIDERS[i].2].as_bool().unwrap_or(true))
        .collect()
}

pub(super) const PREVIEW_TITLE: &str = "Кино · Хочу перемен";
const PREVIEW_TTML: &str = "https://lrc.red/s/TCADG1798150.ttml";

pub(super) fn preview_sample() -> Option<Match> {
    use std::{fs, io::Read};
    let test = crate::config::test();
    let root = if test { crate::config::test_root().as_path() } else { crate::config::root() };
    let path = root.join("cache/lyrics-preview/TCADG1798150.ttml");
    if let Ok(file) = fs::File::open(&path) {
        let mut xml = String::new();
        if file.take(512 * 1024 + 1).read_to_string(&mut xml).is_ok()
            && let Some(found) = parse_preview_sample(&xml)
        {
            return Some(found);
        }
    }

    if test {
        return Some(Match::local(Lyrics::Synced(parse_lrc(concat!(
            "[00:00]<00:00>Сквозь <00:01>тишину <00:02>за окном<00:03>\n",
            "[00:03]<00:03>Первый <00:04>свет <00:05>на горизонте<00:06>\n",
            "[00:06]<00:06>Город <00:07>проснётся <00:08>потом<00:09>\n",
            "[00:17]<00:17>И <00:18>свет <00:19>коснётся <00:20>окон<00:21>\n",
            "[00:21]<00:21>Наступает <00:22>новый <00:23>день<00:24>",
        )))));
    }
    let agent = super::details::external_agent();
    let xml = body(agent.get(PREVIEW_TTML)).ok().flatten()?;
    let found = parse_preview_sample(&xml)?;
    let directory = path.parent()?;
    if fs::create_dir_all(directory).is_ok()
        && gtk::glib::file_set_contents(&path, xml.as_bytes()).is_ok()
    {
        crate::config::record_change("WRITE", &path, "Cache the word-timed local lyrics preview");
    }
    Some(found)
}

fn parse_preview_sample(xml: &str) -> Option<Match> {
    let lines = parse_ttml(xml);
    let spoken = lines.iter().filter(|line| !line.words.trim().is_empty()).count();
    let word_timed = lines.iter().filter(|line| line.timing.len() >= 2).count();
    if spoken < 2 || word_timed * 2 < spoken {
        return None;
    }
    let mut found = Match::online(
        Lyrics::Synced(lines), 1, Some("https://lrc.red/s/TCADG1798150".into()),
    );
    found.duration_s = Some(293.);
    Some(found)
}

fn timing_quality(lyrics: &Lyrics, prefer_words: bool) -> u8 {
    match lyrics {
        Lyrics::Synced(lines) if prefer_words && lines.iter().any(|line| !line.timing.is_empty()) => 3,
        Lyrics::Synced(_) => 2,
        Lyrics::Plain(_) => 1,
        Lyrics::Notice(_) => 0,
    }
}

pub(super) fn lookup_one(agent: &ureq::Agent, track: &Track, provider: usize) -> Result<Match, String> {
    let Some(&(name, _, _)) = PROVIDERS.get(provider) else {
        return Err("Неизвестный источник текста.".into());
    };
    if crate::config::test() {
        return Err(format!("{name}: внешний поиск отключён для изолированной проверки."));
    }
    if provider == 3 && youtube_id(track).is_none() {
        return Err("Для SimpMusic нужен идентификатор YouTube. Выберите другой источник текста.".into());
    }
    from_provider(agent, track, provider)
        .map_err(|_| format!("{name}: источник недоступен. Проверьте подключение и прокси."))?
        .ok_or_else(|| format!("{name}: текст для этой записи не найден."))
}

fn from_provider(
    agent: &ureq::Agent,
    track: &Track,
    provider: usize,
) -> Result<Option<Match>, ()> {
    let result = match provider {
        0 => lrclib(agent, track),
        1 => lrcred(agent, track),
        2 => kugou(agent, track),
        3 => simpmusic(agent, track),
        4 => better_lyrics(agent, track),
        5 => unison(agent, track),
        _ => Ok(None),
    }?;
    Ok(result.filter(|found| found.fits_duration(track)))
}

fn lrclib(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    let mut request = agent
        .get("https://lrclib.net/api/get")
        .header("User-Agent", super::details::CLIENT)
        .query("artist_name", &track.artist)
        .query("track_name", &track.title);
    if let Some(album) = track.album_title.as_deref().filter(|s| !s.is_empty()) {
        request = request.query("album_name", album);
    }
    if let Some(duration) = track.duration_s.filter(|d| *d > 0. && *d <= 3600.) {
        request = request.query("duration", duration.round().to_string());
    }
    if let Some(exact) = json(request)?.as_ref()
        .filter(|item| same_track(item, "trackName", "artistName", track))
        .and_then(lrclib_entry)
    {
        return Ok(Some(exact));
    }
    let matches = json(
        agent
            .get("https://lrclib.net/api/search")
            .header("User-Agent", super::details::CLIENT)
            .query("artist_name", &track.artist)
            .query("track_name", &track.title),
    )?;
    let mut matching: Vec<_> = matches
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| same_track(item, "trackName", "artistName", track))
        .filter_map(|item| Some((item, lrclib_entry(item)?)))
        .collect();
    matching.sort_by_key(|(item, result)| {
        let album_match = item["albumName"].as_str().zip(track.album_title.as_deref())
            .is_some_and(|(found, expected)| super::details::same(found, expected));
        let difference = result.duration_s.zip(track.duration_s)
            .map(|(found, expected)| (found - expected).abs());
        let mismatch = difference.is_some_and(|secs| secs > 3.);
        let has_timing = matches!(&result.lyrics, Lyrics::Synced(_));
        (mismatch, !album_match, !has_timing, difference.map_or(u64::MAX, |secs| (secs * 1000.) as u64))
    });
    Ok(matching.into_iter().next().map(|(_, result)| result))
}

fn lrclib_entry(value: &Value) -> Option<Match> {
    let lyrics = from_json_lrc(value)?;
    let location = value["id"].as_u64().map(|id| format!("https://lrclib.net/tracks/{id}"));
    let mut found = Match::online(lyrics, 0, location);
    found.duration_s = value["duration"].as_f64().filter(|seconds| *seconds > 0.);
    Some(found)
}

fn from_json_lrc(value: &Value) -> Option<Lyrics> {
    for field in ["richSyncLyrics", "syncedLyrics"] {
        if let Some(text) = value[field].as_str().and_then(synced) {
            return Some(text);
        }
    }
    ["plainLyrics", "plainLyric"]
        .into_iter()
        .filter_map(|field| value[field].as_str())
        .find(|text| !text.trim().is_empty())
        .map(|text| Lyrics::Plain(text.into()))
}

fn lrcred(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    let value = json(
        agent
            .get("https://lrc.red/api/v1")
            .query("q", format!("{} {}", track.title, track.artist)),
    )?;
    let best = value
        .as_ref()
        .and_then(|v| v["results"].as_array())
        .into_iter()
        .flatten()
        .filter(|item| same_track(item, "track_name", "artist_name", track))
        .max_by_key(|item| {
            item["timing_type"]
                .as_str()
                .is_some_and(|v| v.contains("word"))
        });
    let Some(best) = best else { return Ok(None); };
    let Some(url) = best["lyricsUrl"].as_str() else { return Ok(None); };
    let url = if url.starts_with('/') && !url.starts_with("//") {
        format!("https://lrc.red{url}")
    } else if url.starts_with("https://lrc.red/") {
        url.to_string()
    } else {
        return Ok(None);
    };
    let Some(text) = body(agent.get(&url))? else {
        return Ok(None);
    };
    let lines = parse_ttml(&text);
    if lines.is_empty() {
        return Ok(None);
    }
    let location = best["isrc"].as_str()
        .filter(|id| id.len() == 12 && id.bytes().all(|c| c.is_ascii_alphanumeric()))
        .map(|id| format!("https://lrc.red/s/{id}"))
        .unwrap_or(url);
    let mut found = Match::online(Lyrics::Synced(lines), 1, Some(location));
    found.raw_ttml = Some(text);
    Ok(Some(found))
}

fn same_track(item: &Value, title: &str, artist: &str, track: &Track) -> bool {
    fn normalized(value: &str) -> String {
        value
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    }
    item[title]
        .as_str()
        .is_some_and(|name| normalized(name) == normalized(&track.title))
        && item[artist]
            .as_str()
            .is_some_and(|name| normalized(name) == normalized(&track.artist))
        && track
            .duration_s
            .zip(item["duration"].as_f64())
            .is_none_or(|(a, b)| {
                let seconds = if b > 10_000. { b / 1000. } else { b };
                (a - seconds).abs() <= 8.
            })
}

fn kugou(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    let mut request = agent
        .get("https://lyrics.kugou.com/search")
        .query("ver", "1")
        .query("man", "yes")
        .query("client", "pc")
        .query("keyword", format!("{} - {}", track.artist, track.title));
    if let Some(seconds) = track.duration_s {
        request = request.query("duration", format!("{:.0}", seconds * 1000.));
    }
    let value = json(request)?;
    let Some(item) = value
        .as_ref()
        .and_then(|v| v["candidates"].as_array())
        .into_iter()
        .flatten()
        .find(|item| same_track(item, "song", "singer", track))
    else {
        return Ok(None);
    };
    let Some(key) = item["accesskey"].as_str() else {
        return Ok(None);
    };
    let id = item["id"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| item["id"].as_u64().map(|id| id.to_string()));
    let Some(id) = id else { return Ok(None) };
    let value = json(
        agent
            .get("https://lyrics.kugou.com/download")
            .query("fmt", "lrc")
            .query("charset", "utf8")
            .query("client", "pc")
            .query("ver", "1")
            .query("id", id)
            .query("accesskey", key),
    )?;
    let Some(encoded) = value.as_ref().and_then(|v| v["content"].as_str()) else {
        return Ok(None);
    };
    let bytes = gtk::glib::base64_decode(encoded);
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|_| ())?;
    Ok(synced(text.strip_prefix('\u{feff}').unwrap_or(text))
        .map(|lyrics| Match::online(lyrics, 2, None)))
}

fn youtube_id(track: &Track) -> Option<&str> {
    track
        .playback_ref
        .iter()
        .chain([&track.reference])
        .find_map(|reference| {
            ["file:youtube:", "file:yt:", "youtube:", "yt:"]
                .iter()
                .find_map(|prefix| reference.strip_prefix(prefix))
        })
        .filter(|id| {
            id.len() == 11
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

fn simpmusic(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    let Some(id) = youtube_id(track) else { return Ok(None) };
    let url = format!("https://api-lyrics.simpmusic.org/v1/{id}");
    let value = json(
        agent
            .get(&url)
            .header("User-Agent", "SimpMusicLyrics/1.0")
            .header("Accept", "application/json"),
    )?;
    Ok(value
        .as_ref()
        .and_then(|v| v["data"].as_array())
        .into_iter()
        .flatten()
        .filter(|item| {
            track
                .duration_s
                .zip(item["durationSeconds"].as_f64())
                .is_none_or(|(a, b)| (a - b).abs() <= 10.)
        })
        .find_map(from_json_lrc)
        .map(|lyrics| Match::online(lyrics, 3, Some(url))))
}

fn better_lyrics(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    const URL: &str = "https://lyrics-api.boidu.dev/getLyrics";
    let request = || {
        let req = agent.get(URL)
            .header("Accept", "application/json")
            .query("s", &track.title)
            .query("a", &track.artist);
        if let Some(seconds) = track.duration_s.filter(|d| d.is_finite() && *d > 0.) {
            req.query("d", format!("{seconds:.0}"))
        } else {
            req
        }
    };
    let parse = |value: Option<Value>| {
        let value = value?;
        timed_text(value["ttml"].as_str()?, "ttml", 4)
    };
    if let Some(album) = track.album_title.as_deref().filter(|name| !name.trim().is_empty())
        && let Some(result) = parse(json(request().query("al", album))?)
    {
        return Ok(Some(result));
    }
    Ok(parse(json(request())?))
}

fn unison(agent: &ureq::Agent, track: &Track) -> Result<Option<Match>, ()> {
    let request = || agent.get("https://unison.boidu.dev/lyrics").header("Accept", "application/json");
    let parse = |value: Option<Value>| {
        let value = value?;
        if value["success"].as_bool() != Some(true) {
            return None;
        }
        let data = &value["data"];
        timed_text(data["lyrics"].as_str()?, data["format"].as_str().unwrap_or(""), 5)
    };
    if let Some(id) = youtube_id(track)
        && let Some(result) = parse(json(request().query("v", id))?)
    {
        return Ok(Some(result));
    }
    let mut req = request().query("song", &track.title).query("artist", &track.artist);
    if let Some(album) = track.album_title.as_deref().filter(|name| !name.trim().is_empty()) {
        req = req.query("album", album);
    }
    if let Some(seconds) = track.duration_s.filter(|d| d.is_finite() && *d > 0.) {
        req = req.query("duration", format!("{seconds:.0}"));
    }
    Ok(parse(json(req)?))
}

fn timed_text(text: &str, format: &str, provider: usize) -> Option<Match> {
    if text.trim().is_empty() {
        return None;
    }
    let format = format.to_ascii_lowercase();
    let lyrics = match format.as_str() {
        "ttml" => {
            let lines = parse_ttml(text);
            (!lines.is_empty()).then_some(Lyrics::Synced(lines))
        }
        "lrc" => synced(text),
        _ => Some(Lyrics::Plain(text.to_owned())),
    }?;
    let mut found = Match::online(lyrics, provider, None);
    found.raw_ttml = (format == "ttml").then(|| text.to_owned());
    Some(found)
}

fn synced(text: &str) -> Option<Lyrics> {
    let lines = parse_lrc(text);
    (!lines.is_empty()).then_some(Lyrics::Synced(lines))
}

fn json(request: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> Result<Option<Value>, ()> {
    body(request)?
        .map(|value| serde_json::from_str(&value).map_err(|_| ()))
        .transpose()
}

fn body(request: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> Result<Option<String>, ()> {
    let mut response = match request
        .config()
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(404 | 204)) => return Ok(None),
        Err(_) => return Err(()),
    };
    if response.status().as_u16() == 204 {
        return Ok(None);
    }
    response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .map(Some)
        .map_err(|_| ())
}

pub(super) fn parse_ttml(text: &str) -> Vec<LyricLine> {
    if text.len() > 512 * 1024 {
        return Vec::new();
    }
    let Ok(document) = roxmltree::Document::parse_with_options(text, roxmltree::ParsingOptions {
        nodes_limit: 10_000,
        ..Default::default()
    }) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let mut first_agent = None;
    for paragraph in document.descendants().filter(|node| node.has_tag_name("p")) {
        if matches!(ttml_role(paragraph), Some("x-translation" | "x-roman" | "x-bg")) {
            continue;
        }
        let Some(seconds) = paragraph.attribute("begin").and_then(timestamp) else {
            continue;
        };
        let agent = paragraph.ancestors().find_map(|node| {
            node.attributes().find(|attr| attr.name() == "agent").map(|attr| attr.value())
        });
        if first_agent.is_none() {
            first_agent = agent;
        }
        let alternate = agent.zip(first_agent).is_some_and(|(a, b)| a != b);
        let end = paragraph.attribute("end").and_then(timestamp)
            .or_else(|| paragraph.attribute("dur").and_then(timestamp).map(|duration| seconds + duration));
        let mut line = ttml_voice(paragraph, seconds, end, alternate);
        if line.words.trim().is_empty() {
            continue;
        }
        for span in paragraph.descendants().filter(|node| ttml_role(*node) == Some("x-bg")) {
            let start = span.attribute("begin").and_then(timestamp).unwrap_or(seconds);
            let stop = span.attribute("end").and_then(timestamp)
                .or_else(|| span.attribute("dur").and_then(timestamp).map(|dur| start + dur))
                .or(end);
            let backing = ttml_voice(span, start, stop, alternate);
            if !backing.words.trim().is_empty() {
                line.backing = Some(Box::new(backing));
                break;
            }
        }
        lines.push(line);
    }
    lines.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    lines
}

fn ttml_role<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    node.attributes().find(|attribute| attribute.name() == "role").map(|attr| attr.value())
}

fn ttml_voice(
    root: roxmltree::Node<'_, '_>, seconds: f64, end: Option<f64>, alternate: bool,
) -> LyricLine {
    let mut line = LyricLine { seconds, alternate, end, ..LyricLine::default() };
    let mut owner = None;
    for node in root.descendants().filter(|node| node.is_text()) {
        // A nested subtitle belongs only to the voice that contains it.
        let mut role = None;
        for child in node.ancestors().take_while(|ancestor| *ancestor != root) {
            if let Some(value @ ("x-translation" | "x-roman" | "x-bg")) = ttml_role(child) {
                role = Some((child, value));
            }
        }
        if let Some((span, role)) = role {
            if role != "x-bg" {
                let target = if role == "x-roman" { &mut line.romanized } else { &mut line.translated };
                if target.is_none() {
                    let text = span.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()).collect::<String>();
                    if !text.trim().is_empty() {
                        *target = Some(text);
                    }
                }
            }
            continue;
        }
        line.words.push_str(node.text().unwrap_or_default());
        if let Some(span) = node.ancestors().take_while(|ancestor| *ancestor != root)
            .find(|child| child.has_tag_name("span") && child.attribute("begin").is_some())
            && let Some(begin) = span.attribute("begin").and_then(timestamp)
        {
            if owner == Some(span) {
                if let Some(word) = line.timing.last_mut() {
                    word.byte_end = line.words.len();
                }
            } else {
                line.timing.push(LyricWord {
                    begin,
                    end: span.attribute("end").and_then(timestamp).filter(|end| *end >= begin),
                    byte_end: line.words.len(),
                });
                owner = Some(span);
            }
        }
    }
    if !line.timing.windows(2).all(|pair| pair[0].begin <= pair[1].begin) {
        line.timing.clear();
    }
    line
}

fn timestamp(value: &str) -> Option<f64> {
    if let Some(milliseconds) = value.strip_suffix("ms") {
        return Some(milliseconds.parse::<f64>().ok()? / 1000.)
            .filter(|s| s.is_finite() && *s >= 0.);
    }
    let time = value
        .trim_end_matches('s')
        .split(':')
        .try_fold(0., |sum, term| Some(sum * 60. + term.parse::<f64>().ok()?))?;
    Some(time).filter(|s| s.is_finite() && *s >= 0.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_preserves_legacy_priority_and_disabled_positions() {
        let mut prefs = serde_json::json!({"lyrics_provider_first": 3, "lyrics_lrcred": false});
        assert_eq!(configured_order(&prefs), [3, 0, 1, 2, 4, 5]);
        assert_eq!(provider_order(&prefs), [3, 0, 2, 4, 5]);
        prefs["lyrics_provider_order"] = serde_json::json!([
            "lyrics_unison", "unknown", "lyrics_lrcred", "lyrics_unison", null, "lyrics_lrclib"
        ]);
        assert_eq!(provider_order(&prefs), [5, 0, 2, 3, 4]);
        prefs["lyrics_lrcred"] = Value::Bool(true);
        assert_eq!(provider_order(&prefs), [5, 1, 0, 2, 3, 4]);
        prefs["lyrics_provider_order"] = serde_json::json!([]);
        assert_eq!(provider_order(&prefs), [3, 0, 1, 2, 4, 5]);
    }

    #[test]
    fn rejects_timestamps_beyond_the_recording() {
        let track = Track { duration_s: Some(50.), ..Track::default() };
        let matched = Match::online(Lyrics::Synced(parse_lrc("[00:09]Fixture line")), 0, None);
        assert!(matched.fits_duration(&track));
        let wrong_timing = Match::online(Lyrics::Synced(parse_lrc("[01:05]Fixture line")), 0, None);
        assert!(!wrong_timing.fits_duration(&track));
        assert!(!Match { duration_s: Some(65.), ..matched }.fits_duration(&track));
    }

    #[test]
    fn skipped_youtube_provider_is_not_an_empty_response() {
        let mut prefs = serde_json::json!({});
        for (i, (_, _, key)) in PROVIDERS.iter().enumerate() {
            prefs[*key] = Value::Bool(i == 3);
        }
        let result = lookup(&ureq::Agent::new_with_defaults(), &Track::default(), &prefs, |_| {});
        assert!(matches!(result, Err(message) if message.contains("YouTube")));
    }

    #[test]
    fn enhanced_lrc_retains_utf8_ranges_and_absolute_word_intervals() {
        let lines = parse_lrc("[00:10.00]<00:10.00>Привет <00:10.70>мир<00:11.25>");
        assert_eq!(lines[0].words, "Привет мир");
        assert_eq!(lines[0].timing[0].byte_end, "Привет ".len());
        assert_eq!(lines[0].timing[1].end, Some(11.25));
        assert_eq!(lines[0].end, Some(11.25));
    }

    #[test]
    #[ignore = "requires external lyric providers and configured proxy"]
    fn live_lookup_each_metadata_provider() {
        let track = Track {
            title: "Creep".into(),
            artist: "Radiohead".into(),
            duration_s: Some(238.),
            playback_ref: Some("file:youtube:XFkzRNyygfk".into()),
            ..Track::default()
        };
        let agent = super::super::details::external_agent();
        for index in 0..PROVIDERS.len() - 1 {
            let lyrics = from_provider(&agent, &track, index).map(|found| found.map(|found| found.lyrics));
            assert!(
                matches!(lyrics, Ok(Some(Lyrics::Synced(_) | Lyrics::Plain(_)))),
                "provider {}",
                PROVIDERS[index].0
            );
            if index == 1 {
                assert!(
                    matches!(lyrics, Ok(Some(Lyrics::Synced(lines))) if lines.iter().any(|line| !line.timing.is_empty()))
                );
            }
        }
    }

    #[test]
    fn ttml_keeps_word_times_vocal_agents_and_escaped_text() {
        let xml = r#"<tt xmlns:ttm="urn:ttm"><body><div><p ttm:agent="v1" begin="1s" end="2s"><span begin="1s" end="1.4s">A &amp;</span> <span begin="1.5s" end="2s">Б</span></p><p ttm:agent="v2" begin="2s" end="3s">B</p></div></body></tt>"#;
        let lines = parse_ttml(xml);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].words, "A & Б");
        assert_eq!(lines[0].timing[1].byte_end, "A & Б".len());
        assert_eq!(lines[0].timing[0].end, Some(1.4));
        assert!(lines[1].alternate);
    }

    #[test]
    fn ttml_keeps_backing_vocals_and_embedded_subtitles_separate() {
        let xml = r#"<tt xmlns:ttm="urn:ttm"><body><p begin="1s" dur="3s"><span begin="1s" end="2s">Lead</span><span ttm:role="x-bg" begin="2s" end="4s"><span begin="2s" end="3s">Echo</span><span ttm:role="x-translation">Эхо</span><span ttm:role="x-roman">Eko</span></span><span ttm:role="x-translation">Перевод</span><span ttm:role="x-roman">Romanized</span></p></body></tt>"#;
        let lines = parse_ttml(xml);
        assert_eq!(lines[0].words, "Lead");
        assert_eq!(lines[0].end, Some(4.));
        assert_eq!(lines[0].translated.as_deref(), Some("Перевод"));
        assert_eq!(lines[0].romanized.as_deref(), Some("Romanized"));
        let backing = lines[0].backing.as_deref().unwrap();
        assert_eq!(backing.words, "Echo");
        assert_eq!(backing.translated.as_deref(), Some("Эхо"));
        assert_eq!(backing.romanized.as_deref(), Some("Eko"));
        assert_eq!(backing.timing[0].begin, 2.);
        assert_eq!(backing.timing[0].end, Some(3.));
    }
}

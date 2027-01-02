//! Read-only Last.fm metadata. The API key stays in outgoing HTTPS requests.
#[path = "lastfm/access.rs"]
mod access;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Stats {
    pub(super) title: String,
    pub(super) url: String,
    pub(super) listeners: Option<u64>,
    pub(super) plays: Option<u64>,
}

impl Stats {
    pub(super) fn text(&self) -> String {
        let mut values = vec![];
        if let Some(listeners) = self.listeners {
            values.push(format!("Слушатели: {}", grouped(listeners)));
        }
        if let Some(plays) = self.plays {
            values.push(format!("Прослушивания: {}", grouped(plays)));
        }
        format!("Last.fm · {}\n{}", self.title, values.join(" · "))
    }
}

#[derive(Clone)]
pub(super) struct Entry {
    pub(super) title: String,
    pub(super) url: String,
    pub(super) summary: Option<String>,
    pub(super) stats: Option<Stats>,
    pub(super) duration_s: Option<f64>,
    pub(super) tags: Vec<String>,
    pub(super) published: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    MissingKey,
    Unavailable,
    Rejected,
    IdentityMismatch,
    NoBiography,
}

impl Failure {
    pub(super) fn status(self) -> &'static str {
        match self {
            Self::MissingKey => "Last.fm: API-ключ не настроен.",
            Self::Unavailable => "Last.fm временно недоступен.",
            Self::Rejected => "Last.fm отклонил запрос.",
            Self::IdentityMismatch => "Last.fm не подтвердил исполнителя.",
            Self::NoBiography => "Last.fm не вернул подходящую биографию.",
        }
    }
}

pub(super) fn key() -> Option<String> {
    ["HOMEMUSIC_LASTFM_API_KEY", "LASTFM_API_KEY"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .chain(
            crate::config::preference("lastfm_api_key")
                .as_str()
                .map(str::to_owned),
        )
        .map(|key| key.trim().to_string())
        .find(|key| !key.is_empty())
}

/// Public artist metadata is authenticated only to our Hub. It verifies two recordings
/// against the catalog or library before returning any page content.
pub(super) fn public_artist(api: &crate::api::Api, track: &crate::api::Track) -> Result<Entry, Failure> {
    let mut params = vec![("artist", track.artist.as_str())];
    if let Some(reference) = track.artist_ref.as_deref().filter(|r| r.starts_with("dz:")) {
        params.push(("artist_ref", reference));
    }
    let value = api.query_with_timeout("/api/catalog/lastfm-artist", &params, Duration::from_secs(6))
        .map_err(|_| Failure::Unavailable)?;
    parse_public_artist(&value, &track.artist)
}

fn parse_public_artist(value: &Value, artist: &str) -> Result<Entry, Failure> {
    match value["status"].as_str() {
        Some("ok") => parse_response(value, "artist", artist, artist),
        Some("mismatch") => Err(Failure::IdentityMismatch),
        _ => Err(Failure::Unavailable),
    }
}

pub(super) fn lookup(
    agent: &ureq::Agent,
    key: &str,
    kind: &str,
    name: &str,
    artist: &str,
    language: &str,
) -> Option<Entry> {
    lookup_checked(agent, key, kind, name, artist, language).ok()
}

pub(super) fn lookup_checked(
    agent: &ureq::Agent,
    key: &str,
    kind: &str,
    name: &str,
    artist: &str,
    language: &str,
) -> Result<Entry, Failure> {
    access::request((key, kind, name, artist, language), |left| {
        let entity = if kind == "song" { "track" } else { kind };
        let mut request = agent
            .get("https://ws.audioscrobbler.com/2.0/")
            .header("User-Agent", super::CLIENT)
            .header("Accept-Language", language)
            .query("lang", language)
            .query("api_key", key)
            .query("format", "json")
            .query("method", format!("{entity}.getInfo"))
            .query("artist", artist)
            .query("autocorrect", "0");
        if entity != "artist" {
            request = request.query(entity, name);
        }
        let response = request
            .config()
            .timeout_global(Some(left))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .call()
            .map_err(|_| Failure::Unavailable)?;
        let code = response.status().as_u16();
        if matches!(code, 403 | 429) {
            let retry = response.headers().get("Retry-After").and_then(|h| h.to_str().ok()).unwrap_or("");
            return Ok(access::Response::refused(code, retry));
        }
        if !response.status().is_success() {
            return Err(if (400..500).contains(&code) { Failure::Rejected } else { Failure::Unavailable });
        }
        let value = response.into_body().read_json::<Value>().map_err(|_| Failure::Unavailable)?;
        if count(&value["error"]) == Some(29) {
            return Ok(access::Response::refused(429, ""));
        }
        Ok(access::Response { answer: parse_response(&value, entity, name, artist), pause: 0 })
    })
}

fn parse_response(value: &Value, entity: &str, name: &str, artist: &str) -> Result<Entry, Failure> {
    if let Some(code) = count(&value["error"]) {
        return Err(match code {
            6 => Failure::IdentityMismatch,
            8 | 11 | 16 | 29 => Failure::Unavailable,
            _ => Failure::Rejected,
        });
    }
    parse(&value[entity], entity, name, artist).ok_or(Failure::IdentityMismatch)
}

fn parse(value: &Value, entity: &str, name: &str, artist: &str) -> Option<Entry> {
    let title = value["name"].as_str()?;
    let returned_artist = match entity {
        "track" => value["artist"]["name"].as_str()?,
        "album" => value["artist"].as_str()?,
        _ => title,
    };
    if !super::same(title, name) || !super::same(returned_artist, artist) {
        return None;
    }
    let url = public_url(value["url"].as_str()?)?;
    let summary = value[if entity == "artist" { "bio" } else { "wiki" }]["summary"]
        .as_str()
        .map(plain_summary)
        .filter(|text| !text.is_empty());
    let counts = if entity == "artist" { &value["stats"] } else { value };
    let listeners = count(&counts["listeners"]);
    let plays = count(&counts["playcount"]);
    let stats = (listeners.is_some() || plays.is_some()).then(|| Stats {
        title: title.to_string(),
        url: url.clone(),
        listeners,
        plays,
    });
    Some(Entry {
        title: title.to_string(),
        url,
        summary,
        stats,
        duration_s: (entity == "track").then(|| count(&value["duration"])).flatten()
            .filter(|ms| *ms > 0).map(|ms| ms as f64 / 1000.),
        tags: value[if entity == "artist" { "tags" } else { "toptags" }]["tag"].as_array().into_iter().flatten()
            .filter_map(|tag| tag["name"].as_str()).take(6).map(str::to_owned).collect(),
        published: value["wiki"]["published"].as_str().filter(|date| !date.trim().is_empty())
            .map(str::to_owned),
    })
}

pub(super) fn public_url(url: &str) -> Option<String> {
    let path = url
        .strip_prefix("https://www.last.fm/music/")
        .or_else(|| url.strip_prefix("http://www.last.fm/music/"))?;
    Some(format!("https://www.last.fm/music/{path}"))
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            result.push('\u{202f}');
        }
        result.push(digit);
    }
    result
}

fn plain_summary(summary: &str) -> String {
    let mut plain = String::new();
    let mut remaining = summary;
    while let Some(open) = remaining.find('<') {
        plain.push_str(&remaining[..open]);
        let trailing = &remaining[open..];
        let Some((element, rest)) = trailing.split_once('>') else {
            remaining = trailing;
            break;
        };
        if element.starts_with("<a ")
            && (rest.starts_with("Read more on Last.fm</a>")
                || rest.starts_with("Подробнее на Last.fm</a>")
                || rest.starts_with("Читать на Last.fm</a>"))
        {
            remaining = "";
            break;
        }
        if ["<br", "<br/", "</p", "</div"].contains(&element) {
            plain.push('\n');
        }
        remaining = rest;
    }
    plain.push_str(remaining);
    let mut decoded = String::new();
    let mut parts = plain.split('&');
    decoded.push_str(parts.next().unwrap_or_default());
    for part in parts {
        if let Some((entity, rest)) = part.split_once(';') {
            let value = match entity {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some(' '),
                _ => entity.strip_prefix('#').and_then(|number| {
                    if let Some(hex) = number.strip_prefix('x') {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else {
                        number.parse::<u32>().ok().and_then(char::from_u32)
                    }
                }),
            };
            if let Some(value) = value {
                decoded.push(value);
                decoded.push_str(rest);
                continue;
            }
        }
        decoded.push('&');
        decoded.push_str(part);
    }
    decoded.trim().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn artist_api_failures_distinguish_rejection_unavailability_and_identity() {
        use super::{Failure, parse_response};
        use serde_json::json;

        assert!(matches!(parse_response(&json!({"error": 10}), "artist", "Kate Bush", "Kate Bush"),
            Err(Failure::Rejected)));
        assert!(matches!(parse_response(&json!({"error": 29}), "artist", "Kate Bush", "Kate Bush"),
            Err(Failure::Unavailable)));
        let other_artist = json!({"artist": {
            "name": "Peter Gabriel", "url": "https://www.last.fm/music/Peter+Gabriel",
            "bio": {"summary": "Verified biography of a different artist."}
        }});
        assert!(matches!(parse_response(&other_artist, "artist", "Kate Bush", "Kate Bush"),
            Err(Failure::IdentityMismatch)));
        let artist_without_bio = json!({"artist": {
            "name": "Kate Bush", "url": "https://www.last.fm/music/Kate+Bush"
        }});
        assert!(parse_response(&artist_without_bio, "artist", "Kate Bush", "Kate Bush")
            .is_ok_and(|entry| entry.summary.is_none()));
    }

    #[test]
    fn public_artist_requires_a_verified_matching_name_and_keeps_artist_tags() {
        use super::{Failure, parse_public_artist};
        use serde_json::json;

        let page = json!({"status": "ok", "artist": {
            "name": "Test Band", "url": "https://www.last.fm/music/Test+Band",
            "bio": {"summary": "Описание группы"}, "stats": {"listeners": 55, "playcount": 125},
            "tags": {"tag": [{"name": "rock"}]}
        }});
        let entry = parse_public_artist(&page, "Test Band").unwrap();
        assert_eq!(entry.stats.unwrap().listeners, Some(55));
        assert_eq!(entry.tags, ["rock"]);
        assert!(matches!(parse_public_artist(&page, "Other"), Err(Failure::IdentityMismatch)));
        assert!(matches!(parse_public_artist(&json!({"status": "mismatch"}), "Test Band"), Err(Failure::IdentityMismatch)));
        assert!(matches!(parse_public_artist(&json!({"status": "unavailable"}), "Test Band"), Err(Failure::Unavailable)));
    }

    #[test]
    fn exact_track_retains_reported_counts_and_cleans_the_summary() {
        let mut track = serde_json::json!({
            "name": "Believe", "artist": { "name": "Cher" },
            "url": "http://www.last.fm/music/Cher/_/Believe",
            "listeners": "9000", "playcount": 11760,
            "wiki": { "summary": "Cher &amp; co.<br/>It&#39;s a song. <a href=\"http://www.last.fm/music/Cher/_/Believe\">Read more on Last.fm</a>" }
        });
        let found = super::parse(&track, "track", "Believe", "Cher").unwrap();
        assert_eq!(found.url, "https://www.last.fm/music/Cher/_/Believe");
        assert_eq!(found.summary.as_deref(), Some("Cher & co.\nIt's a song."));
        assert_eq!(found.stats.unwrap().listeners, Some(9000));
        assert!(super::parse(&track, "track", "Believe", "Another artist").is_none());

        track["wiki"] = serde_json::Value::Null;
        let found = super::parse(&track, "track", "Believe", "Cher").unwrap();
        assert!(found.summary.is_none());
        assert_eq!(found.stats.unwrap().plays, Some(11760));
    }
}

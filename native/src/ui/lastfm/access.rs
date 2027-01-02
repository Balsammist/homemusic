//! Direct GTK requests use their own key and refusal window, independent of the Hub.
use super::{Entry, Failure};
use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::{BuildHasher, Hash},
    sync::{LazyLock, Mutex, TryLockError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PAUSE: &str = "lastfm_api_pause_until";
const INTERVAL: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_secs(5);
const TTL: Duration = Duration::from_secs(600);
type Answer = Result<Entry, Failure>;

#[derive(Default)]
struct Access {
    until: u64,
    next: Option<Instant>,
    cache: HashMap<u64, (Instant, Entry)>,
    hashes: RandomState,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn refusal(status: u16, retry: &str, now: u64) -> u64 {
    let minimum = if status == 403 { 86400 } else { 900 };
    let retry = retry.trim();
    let seconds = retry
        .parse::<u64>()
        .ok()
        .or_else(|| {
            // IMF-fixdate, e.g. Wed, 21 Oct 2015 07:28:00 GMT.
            let [_, day, month, year, clock, "GMT"] =
                retry.split_whitespace().collect::<Vec<_>>()[..]
            else {
                return None;
            };
            let months = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let month = months.iter().position(|m| *m == month)? as i32 + 1;
            let [hour, minute, second] = clock.split(':').collect::<Vec<_>>()[..] else {
                return None;
            };
            let date = gtk::glib::DateTime::from_utc(
                year.parse().ok()?,
                month,
                day.parse().ok()?,
                hour.parse().ok()?,
                minute.parse().ok()?,
                second.parse::<u8>().ok()? as f64,
            )
            .ok()?;
            Some(u64::try_from(date.to_unix()).ok()?.saturating_sub(now))
        })
        .unwrap_or_default();
    now.saturating_add(seconds.clamp(minimum, i32::MAX as u64))
}

pub(super) struct Response {
    pub answer: Answer,
    pub pause: u64,
}

impl Response {
    pub fn refused(status: u16, retry: &str) -> Self {
        let failure = if status == 403 {
            Failure::Rejected
        } else {
            Failure::Unavailable
        };
        Self {
            answer: Err(failure),
            pause: refusal(status, retry, now()),
        }
    }
}

pub(super) fn request(
    identity: impl Hash,
    send: impl FnOnce(Duration) -> Result<Response, Failure>,
) -> Answer {
    static ACCESS: LazyLock<Mutex<Access>> = LazyLock::new(Default::default);
    let deadline = Instant::now() + TIMEOUT;
    // Only worker threads enter here. A slow request counts against each waiter's deadline.
    let mut state = loop {
        match ACCESS.try_lock() {
            Ok(state) => break state,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => return Err(Failure::Unavailable),
        }
    };
    let id = state.hashes.hash_one(identity);
    state.cache.retain(|_, (at, _)| at.elapsed() < TTL);
    if let Some((_, entry)) = state.cache.get(&id) {
        return Ok(entry.clone());
    }
    let saved = crate::config::preference(PAUSE)
        .as_u64()
        .unwrap_or_default();
    if state.until.max(saved) > now() {
        return Err(Failure::Unavailable);
    }
    if let Some(next) = state.next {
        if next >= deadline {
            return Err(Failure::Unavailable);
        }
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let left = deadline
        .checked_duration_since(Instant::now())
        .ok_or(Failure::Unavailable)?;
    state.next = Some(Instant::now() + INTERVAL);
    let response = send(left)?;
    if response.pause > 0 {
        state.until = response.pause;
        if crate::config::update_settings(&[(PAUSE, state.until.into())], &[]).is_err() {
            eprintln!("Last.fm: не удалось сохранить срок паузы");
        }
    }
    if let Ok(entry) = &response.answer {
        if state.cache.len() >= 64 {
            if let Some(oldest) = state
                .cache
                .iter()
                .min_by_key(|(_, (at, _))| at)
                .map(|(id, _)| *id)
            {
                state.cache.remove(&oldest);
            }
        }
        state.cache.insert(id, (Instant::now(), entry.clone()));
    }
    response.answer
}

#[test]
fn refusal_deadlines() {
    assert_eq!(refusal(403, "0", 10), 86410);
    assert_eq!(refusal(429, "invalid", 10), 910);
    assert_eq!(refusal(429, "7200", 10), 7210);
    assert_eq!(refusal(429, "Thu, 01 Jan 1970 01:00:00 GMT", 10), 3600);
}

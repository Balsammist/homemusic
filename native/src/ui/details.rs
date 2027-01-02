//! Track details fetched on a worker; GTK widgets stay on the main context.
#[path = "lastfm.rs"]
mod lastfm;
use crate::api::{Api, Track};
use gtk::{glib, prelude::*};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) fn reader_workers() -> &'static super::Network {
    static WORKERS: OnceLock<super::Network> = OnceLock::new();
    WORKERS.get_or_init(|| super::Network::with_capacity(3, 12))
}

pub(super) const CLIENT: &str = "HomeMusic-Native/0.1 (https://github.com/justman-1/HomeMusic-public)";

thread_local! {
    static TEST_STATE: RefCell<Value> = const { RefCell::new(Value::Null) };
    static TEST_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Minimal observable state for the existing local test socket; never includes lyric text.
pub(super) fn test_state() -> Value {
    TEST_STATE.with(|state| state.borrow().clone())
}

fn update_test_state(generation: u64, update: impl FnOnce(&mut Value)) {
    if generation != 0 && TEST_GENERATION.with(|current| current.get() == generation) {
        TEST_STATE.with(|state| update(&mut state.borrow_mut()));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LyricDocument {
    Plain,
    Synced,
}

impl LyricDocument {
    fn from_lyrics(lyrics: &Lyrics) -> Option<Self> {
        match lyrics {
            Lyrics::Plain(_) => Some(Self::Plain),
            Lyrics::Synced(_) => Some(Self::Synced),
            Lyrics::Notice(_) => None,
        }
    }

    fn should_show(previous: Option<(u64, Self)>, request: u64, next: Option<Self>) -> bool {
        !matches!(previous, Some((id, kind)) if id == request
            && !(kind == Self::Plain && next == Some(Self::Synced)))
    }
}

enum Event {
    Lyrics(u64, Result<super::lyric_sources::Match, String>, Vec<RomanizedLine>),
    Translation(u64, Result<Vec<String>, String>),
    Info(Result<Info, String>),
    CachedInfo(Info),
    Metadata(TrackFacts),
    LastFm(lastfm::Entry),
    LastFmStatus(lastfm::Failure),
    YoutubeViews(String, u64),
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Info {
    text: String,
    source: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stats: Option<lastfm::Stats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    published: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct LyricLine {
    pub(super) seconds: f64,
    pub(super) words: String,
    #[serde(default)]
    pub(super) timing: Vec<LyricWord>,
    #[serde(default)]
    pub(super) alternate: bool,
    #[serde(default)]
    pub(super) end: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) backing: Option<Box<LyricLine>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) romanized: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) translated: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct LyricWord {
    pub(super) begin: f64,
    pub(super) end: Option<f64>,
    pub(super) byte_end: usize,
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) enum Lyrics {
    Synced(Vec<LyricLine>),
    Plain(String),
    Notice(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LyricsRequest {
    Open,
    Update,
    Refetch,
}

struct LyricRow {
    line: LyricLine,
    label: gtk::Label,
    ink: super::lyric_display::LyricInk,
    subtitle: Option<gtk::Label>,
    translation: RefCell<Option<gtk::Label>>,
    container: super::lyric_display::LyricVisual,
    glyph_ends: Vec<usize>,
    backing: Option<BackingVocal>,
    phase: Cell<&'static str>,
    paint: Cell<Option<LyricPaint>>,
}

impl LyricRow {
    fn set_translation(&self, words: &str, appearance: super::settings::LyricsAppearance) {
        let mut translation = self.translation.borrow_mut();
        if words.trim().is_empty() {
            if let Some(label) = translation.as_ref() {
                label.set_visible(false);
            }
            return;
        }
        let label = translation.get_or_insert_with(|| {
            let label = text("");
            label.add_css_class("lyrics-subtitle");
            self.container.append(&label);
            label
        });
        let active = self.phase.get() == "karaoke-active";
        appearance.format_line(label, active, self.line.alternate);
        label.set_opacity(if active { 1. } else { 0.52 });
        label.set_text(words);
        label.set_visible(true);
    }
}

struct BackingVocal {
    label: gtk::Label,
    ink: super::lyric_display::LyricInk,
    reveal: gtk::Revealer,
    glyph_ends: Vec<usize>,
    paint: Cell<Option<LyricPaint>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LyricPaint {
    pub(super) count: usize,
    pub(super) step: u8,
    pub(super) style: super::settings::LyricsStyle,
    pub(super) emphasis: Option<LyricAccent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LyricAccent {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) phase: u8,
    pub(super) duration_ms: u32,
}

impl LyricLine {
    pub(super) fn timed_end(&self) -> Option<f64> {
        self.end.or_else(|| self.timing.last().and_then(|word| word.end))
            .filter(|end| end.is_finite() && *end > self.seconds)
    }

    pub(super) fn glyph_ends(&self) -> Vec<usize> {
        self.words
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .collect()
    }

    fn line_end(&self, next: Option<f64>) -> Option<f64> {
        let stated_end = self.end.filter(|end| *end > self.seconds);
        match (stated_end, next.filter(|next| *next > self.seconds)) {
            (Some(end), Some(next)) => Some(end.min(next)),
            (end, next) => end.or(next),
        }
    }

    fn word_finish(&self, index: usize, line_end: Option<f64>) -> f64 {
        let current = &self.timing[index];
        let previous = index.checked_sub(1).map(|i| &self.timing[i]);
        let following = self.timing.get(index + 1);
        let inferred_finish = current.begin
            + previous.map_or(0.7, |word| {
                (word.end.unwrap_or(current.begin) - word.begin).clamp(0.2, 1.2)
            });
        let deadline = following
            .map_or(f64::INFINITY, |word| word.begin)
            .min(line_end.unwrap_or(f64::INFINITY));
        current
            .end
            .filter(|end| *end > current.begin)
            .or_else(|| following.map(|word| word.begin))
            .or_else(|| self.end.filter(|end| *end > self.seconds))
            .unwrap_or(inferred_finish)
            .min(deadline)
    }

    pub(super) fn progress(
        &self,
        glyph_ends: &[usize],
        position: f64,
        next: Option<f64>,
        smooth: bool,
    ) -> (usize, u8) {
        let reveal = |start: usize, end: usize, begin: f64, finish: f64| {
            let phase = if position >= finish {
                1.
            } else if position <= begin {
                0.
            } else {
                (position - begin) / (finish - begin)
            };
            let glyphs = start as f64 + end.saturating_sub(start) as f64 * phase;
            let steps = (glyphs * 16.).round() as usize;
            (steps / 16, (steps % 16) as u8)
        };
        let glyphs = glyph_ends.len();
        let line_end = self.line_end(next);
        if self.timing.is_empty() {
            if smooth {
                return reveal(
                    0,
                    glyphs,
                    self.seconds,
                    line_end.unwrap_or(self.seconds + 4.),
                );
            }
            return (glyphs, 0);
        }
        let word = self.timing.partition_point(|word| word.begin <= position);
        let Some(index) = word.checked_sub(1) else {
            return (0, 0);
        };
        let current = &self.timing[index];
        let following = self.timing.get(word);
        let end = following.map_or(glyphs, |_| {
            glyph_ends.partition_point(|end| *end <= current.byte_end)
        });
        if !smooth {
            return (end, 0);
        }
        let previous = index.checked_sub(1).map(|i| &self.timing[i]);
        let start = glyph_ends.partition_point(|end| *end <= previous.map_or(0, |w| w.byte_end));
        let finish = self.word_finish(index, line_end);
        reveal(start, end, current.begin, finish)
    }

    // Only an explicit connecting hyphen joins timed syllables. Unspaced
    // scripts and adjacent TTML spans must retain independent accents.
    fn syllable_group(&self, index: usize) -> (usize, usize) {
        let linked = |i: usize| {
            let Some(next) = self.timing.get(i + 1) else { return false };
            let current = &self.timing[i];
            let start = i.checked_sub(1).map_or(0, |j| self.timing[j].byte_end);
            let Some(part) = self.words.get(start..current.byte_end) else { return false };
            let Some(rest) = self.words.get(current.byte_end..next.byte_end) else { return false };
            part.strip_suffix(['-', '‐', '‑'])
                .is_some_and(|stem| stem.ends_with(char::is_alphanumeric))
                && rest.starts_with(char::is_alphanumeric)
        };
        let mut first = index;
        let mut last = index;
        while first > 0 && linked(first - 1) {
            first -= 1;
        }
        while linked(last) {
            last += 1;
        }
        (first, last)
    }

    pub(super) fn paint(
        &self, glyphs: &[usize], now: f64, next: Option<f64>,
        style: super::settings::LyricsStyle, motion: bool,
    ) -> LyricPaint {
        use super::settings::LyricsStyle;
        let (count, step) = self.progress(glyphs, now, next, motion);
        let word = self.timing.partition_point(|word| word.begin <= now);
        let emphasis = if !motion || matches!(style, LyricsStyle::None | LyricsStyle::Simple) {
            None
        } else if let Some(index) = word.checked_sub(1) {
            let (first, last) = if style == LyricsStyle::Expressive {
                self.syllable_group(index)
            } else {
                (index, index)
            };
            let begin = self.timing[first].begin;
            let word = &self.timing[last];
            let previous = first.checked_sub(1).map_or(0, |i| self.timing[i].byte_end);
            let finish = if style == LyricsStyle::Apple {
                word.end.or_else(|| self.timing.get(last + 1).map(|word| word.begin))
                    .unwrap_or(begin + 0.6)
            } else {
                self.word_finish(last, self.line_end(next))
            };
            let phase = ((now - begin) / (finish - begin).max(0.01)).clamp(0., 1.);
            Some(LyricAccent {
                first: glyphs.partition_point(|&end| end <= previous),
                last: glyphs.partition_point(|&end| end <= word.byte_end),
                phase: (phase * 120.).round() as u8,
                duration_ms: ((finish - begin) * 1000.).round() as u32,
            })
        } else if self.timing.is_empty() && count < glyphs.len() {
            // Line-timed lyrics use the visible word around the sweep for emphasis.
            let byte = count.checked_sub(1).map_or(0, |i| glyphs[i]);
            let start = self.words[..byte].rfind(char::is_whitespace)
                .map_or(0, |at| at + self.words[at..].chars().next().unwrap().len_utf8());
            let end = self.words[byte..].find(char::is_whitespace)
                .map_or(self.words.len(), |at| byte + at);
            let first = glyphs.partition_point(|&glyph| glyph <= start);
            let last = glyphs.partition_point(|&glyph| glyph <= end);
            let phase = (count.saturating_sub(first) as f64 + f64::from(step) / 16.)
                / last.saturating_sub(first).max(1) as f64;
            let seconds = self.line_end(next).map_or(4., |end| end - self.seconds);
            (end > start).then_some(LyricAccent {
                first,
                last,
                phase: (phase.min(1.) * 120.).round() as u8,
                duration_ms: (seconds * 1000. * (last - first) as f64 / glyphs.len() as f64).round() as u32,
            })
        } else {
            None
        };
        LyricPaint { count, step, style, emphasis }
    }
}

pub(super) fn paint_highlight(
    label: &gtk::Label,
    glyph_ends: &[usize],
    count: usize,
    fraction: f64,
) {
    let attributes = gtk::pango::AttrList::new();
    let end = |i: usize| glyph_ends[i] as u32;
    let alpha = |from: u32, to: u32, opacity: f64| {
        let mut attr = gtk::pango::AttrInt::new_foreground_alpha((opacity * 65535.).round() as u16);
        attr.set_start_index(from);
        attr.set_end_index(to);
        attributes.insert(attr);
    };
    if count < glyph_ends.len() {
        let start = count.checked_sub(1).map_or(0, end);
        let partial = end(count);
        alpha(start, partial, 0.48 + 0.52 * fraction);
        alpha(partial, u32::MAX, 0.48);
    }
    label.set_attributes(Some(&attributes));
}

pub(super) struct TrackReader {
    pub audio: Rc<dyn Fn() -> Option<gtk::Widget>>,
    pub current: Rc<dyn Fn() -> Option<Track>>,
    pub playing: Rc<dyn Fn() -> bool>,
    pub switch: Rc<dyn Fn(Track, String, bool, bool)>,
    pub initial_tab: String,
    pub reload_lyrics: Rc<dyn Fn()>,
    pub show_lyrics: Rc<dyn Fn(Option<super::lyric_sources::Match>)>,
}

#[derive(Clone, Copy)]
struct LyricsEntrance {
    duration_us: i64,
    last_frame: Option<i64>,
    elapsed_us: i64,
}

impl LyricsEntrance {
    fn paint(state: &Cell<Option<Self>>, viewport: &gtk::ScrolledWindow, frame: i64) {
        let Some(mut entrance) = state.get() else { return };
        if let Some(last) = entrance.last_frame.replace(frame) {
            // Keep the remaining fade visible after a delayed GTK frame.
            entrance.elapsed_us += (frame - last).clamp(0, 25_000);
        }
        let progress = (entrance.elapsed_us as f32 / entrance.duration_us as f32).min(1.);
        if progress >= 1. || !super::motion::enabled(1) {
            viewport.set_opacity(1.);
            state.set(None);
        } else {
            // Fade only the clipped viewport. The document may be many screens tall.
            viewport.set_opacity(f64::from(super::motion::ease_out(progress)));
            state.set(Some(entrance));
        }
    }
}

#[derive(Clone)]
pub(super) struct LyricsSurface {
    pub(super) root: gtk::Overlay,
    pub(super) body: gtk::Box,
    pub(super) scroll: gtk::ScrolledWindow,
    line_box: gtk::Box,
    sync: gtk::ToggleButton,
    rows: Rc<RefCell<Vec<LyricRow>>>,
    gaps: Rc<RefCell<Vec<super::lyric_display::GapIndicator>>>,
    initial_anchor: Rc<Cell<bool>>,
    document_revision: Rc<Cell<u64>>,
    building_rows: Rc<Cell<bool>>,
    entrance: Rc<Cell<Option<LyricsEntrance>>>,
    appearance: Rc<Cell<super::settings::LyricsAppearance>>,
}

impl LyricsSurface {
    pub(super) fn new(appearance: super::settings::LyricsAppearance) -> Self {
        let sync = gtk::ToggleButton::new();
        let sync_content = super::hbox(8);
        sync_content.append(&super::symbol("audio-wave-symbolic"));
        sync_content.append(&super::label("Синхронизация", ""));
        sync.set_child(Some(&sync_content));
        sync.add_css_class("tonal");
        sync.set_widget_name("lyrics-sync");
        sync.update_property(&[gtk::accessible::Property::Label("Синхронизация")]);
        sync.set_halign(gtk::Align::Center);
        sync.set_valign(gtk::Align::End);
        sync.set_margin_bottom(14);
        sync.set_visible(false);
        sync.set_active(appearance.follow);
        let lyrics_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
        lyrics_box.set_margin_top(24);
        lyrics_box.set_margin_bottom(62);
        lyrics_box.set_margin_start(24);
        lyrics_box.set_margin_end(24);
        appearance.decorate(&lyrics_box);
        let lines_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        lyrics_box.append(&lines_box);
        let text_column = super::lyric_display::LyricsColumn::new(&lyrics_box);
        let lyrics_scroll = scroll(&text_column);
        lyrics_scroll.set_overlay_scrolling(false);
        lyrics_scroll.set_focusable(true);
        lyrics_scroll.set_widget_name("lyrics-viewport");
        lyrics_scroll.set_overflow(gtk::Overflow::Hidden);
        let column = gtk::Overlay::new();
        column.set_overflow(gtk::Overflow::Hidden);
        column.set_child(Some(&lyrics_scroll));
        for (edge, align, height) in [
            ("lyrics-fade-top", gtk::Align::Start, 24),
            ("lyrics-fade-bottom", gtk::Align::End, 48),
        ] {
            let fade = gtk::Box::new(gtk::Orientation::Vertical, 0);
            fade.add_css_class(edge);
            fade.set_valign(align);
            fade.set_height_request(height);
            fade.set_can_target(false);
            fade.set_accessible_role(gtk::AccessibleRole::Presentation);
            column.add_overlay(&fade);
        }
        column.add_overlay(&sync);
        let sync_for_input = sync.clone();
        let scroll_input = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll_input.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll_input.connect_scroll(move |_, _, dy| {
            if dy != 0. {
                sync_for_input.set_active(false);
            }
            glib::Propagation::Proceed
        });
        lyrics_scroll.add_controller(scroll_input);
        let scroll_click = gtk::GestureClick::new();
        scroll_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let sync_for_scrollbar = sync.clone();
        scroll_click.connect_pressed(move |_, _, _, _| sync_for_scrollbar.set_active(false));
        lyrics_scroll.vscrollbar().add_controller(scroll_click);
        let scroll_actions = gtk::gio::SimpleActionGroup::new();
        let stop_follow = gtk::gio::SimpleAction::new("stop-follow", None);
        let sync_for_middle = sync.clone();
        stop_follow.connect_activate(move |_, _| sync_for_middle.set_active(false));
        scroll_actions.add_action(&stop_follow);
        lyrics_scroll.insert_action_group("lyrics", Some(&scroll_actions));
        let sync_for_keys = sync.clone();
        let scroll_keys = gtk::EventControllerKey::new();
        scroll_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll_keys.connect_key_pressed(move |_, key, _, _| {
            if matches!(
                key,
                gtk::gdk::Key::Page_Up
                    | gtk::gdk::Key::Page_Down
                    | gtk::gdk::Key::Home
                    | gtk::gdk::Key::End
                    | gtk::gdk::Key::Up
                    | gtk::gdk::Key::Down
            ) {
                sync_for_keys.set_active(false);
            }
            glib::Propagation::Proceed
        });
        lyrics_scroll.add_controller(scroll_keys);
        column.set_vexpand(true);
        Self {
            root: column, body: lyrics_box, scroll: lyrics_scroll, line_box: lines_box, sync,
            rows: Rc::default(), gaps: Rc::default(), initial_anchor: Rc::default(),
            document_revision: Rc::default(),
            building_rows: Rc::default(),
            entrance: Rc::default(),
            appearance: Rc::new(Cell::new(appearance)),
        }
    }

    pub(super) fn configure(&self, appearance: super::settings::LyricsAppearance) {
        if self.appearance.get().follow != appearance.follow {
            self.sync.set_active(appearance.follow);
        }
        self.appearance.set(appearance);
        appearance.decorate(&self.body);
    }

    pub(super) fn clear(&self) {
        self.document_revision.set(self.document_revision.get().wrapping_add(1));
        while let Some(child) = self.line_box.first_child() {
            self.line_box.remove(&child);
        }
        self.rows.borrow_mut().clear();
        self.gaps.borrow_mut().clear();
        self.line_box.set_margin_top(0);
        self.line_box.set_margin_bottom(0);
        self.building_rows.set(false);
        self.prepare_opening(false, 0);
        self.scroll.set_opacity(1.);
        self.sync.set_visible(false);
    }

    fn prepare_opening(&self, follow: bool, mode: u32) {
        let pending = follow && self.sync.is_active();
        let entrance = super::motion::enabled(mode).then_some(LyricsEntrance {
            duration_us: if mode == 2 { 200_000 } else { 150_000 },
            last_frame: None,
            elapsed_us: 0,
        });
        self.initial_anchor.set(pending);
        self.entrance.set(entrance);
        self.line_box.set_opacity(if pending || entrance.is_some() { 0. } else { 1. });
    }

    pub(super) fn populate(
        &self, lines: Vec<LyricLine>, versions: &[RomanizedLine], seek: Rc<dyn Fn(f64)>,
        offset: Rc<Cell<f64>>, test_generation: u64,
    ) {
        let mut gaps = super::lyric_display::lyric_gaps(&lines).into_iter().peekable();
        self.populate_rows(lines.into_iter().enumerate(), &mut gaps, versions, &seek, &offset, test_generation);
    }

    fn set_opening_insets(&self) {
        let page = self.scroll.vadjustment().page_size();
        let anchor = page * super::lyric_display::LYRICS_ANCHOR;
        self.line_box.set_margin_top(anchor.ceil() as i32);
        self.line_box.set_margin_bottom((page - anchor).ceil() as i32);
    }

    fn populate_rows(
        &self, lines: impl Iterator<Item = (usize, LyricLine)>,
        intervals: &mut std::iter::Peekable<impl Iterator<Item = super::lyric_display::LyricGap>>,
        versions: &[RomanizedLine], seek: &Rc<dyn Fn(f64)>, offset: &Rc<Cell<f64>>, test_generation: u64,
    ) {
        let appearance = self.appearance.get();
        let lines_box = &self.line_box;
        let mut gap_widgets = self.gaps.borrow_mut();
        let mut rows = self.rows.borrow_mut();
        for (i, mut line) in lines {
            if intervals.peek().is_some_and(|gap| gap.before_line == i)
                && let Some(interval) = intervals.next()
            {
                let gap = super::lyric_display::GapIndicator::new(interval);
                if appearance.neutral_color() {
                    gap.widget.add_css_class("neutral");
                }
                lines_box.append(&gap.widget);
                gap_widgets.push(gap);
            }
            let secondary = if appearance.romanize {
                line.display_romanized(versions.get(i), appearance.romanize_main)
            } else {
                None
            };
            let label = gtk::Label::new(Some(if line.words.is_empty() { "♪" } else { &line.words }));
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_xalign(0.);
            appearance.format_line(&label, false, line.alternate);
            if rows.is_empty() {
                update_test_state(test_generation, |state| {
                    state["label_alignment"] =
                        serde_json::json!(label.xalign());
                });
            }
            if appearance.seek {
                label.set_cursor_from_name(Some("pointer"));
                label.add_css_class("seek-lyric");
                label.set_focusable(true);
                label.set_tooltip_text(Some("Перейти к этой строке"));
                let line_seek = seek.clone();
                let at = line.seconds;
                let mouse_offset = offset.clone();
                super::search::click_on_release(&label, move || line_seek((at - mouse_offset.get()).max(0.)));
                let keys = gtk::EventControllerKey::new();
                let line_seek = seek.clone();
                let key_offset = offset.clone();
                keys.connect_key_pressed(move |_, key, _, _| {
                    if matches!(
                        key,
                        gtk::gdk::Key::Return | gtk::gdk::Key::space
                    ) {
                        line_seek((at - key_offset.get()).max(0.));
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                });
                label.add_controller(keys);
            }
            label.add_css_class("karaoke-line");
            label.add_css_class("karaoke-future");

            let container = super::lyric_display::LyricVisual::new();
            container.add_css_class("lyrics-line-row");
            container.set_margin_bottom(16);
            let ink = super::lyric_display::LyricInk::new(&label);
            container.append(&ink);
            let subtitle = secondary.map(|words| {
                let secondary = text(&words);
                secondary.add_css_class("lyrics-subtitle");
                appearance.format_line(&secondary, false, line.alternate);
                container.append(&secondary);
                secondary
            });
            lines_box.append(&container);
            let glyph_ends = line.glyph_ends();
            let backing = line.backing.as_mut().map(|voice| {
                let secondary = if appearance.romanize {
                    let local = versions.get(i).and_then(|line| line.backing.as_deref());
                    voice.display_romanized(local, appearance.romanize_main)
                } else {
                    None
                };
                let label = text(&voice.words);
                label.add_css_class("lyrics-backing");
                appearance.format_line(&label, false, voice.alternate);
                label.set_opacity(0.52);
                let ink = super::lyric_display::LyricInk::new(&label);
                let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
                content.append(&ink);
                let translated = voice.translated.as_deref().filter(|_| appearance.source_translation);
                for words in secondary.as_deref().into_iter().chain(translated) {
                    let subtitle = text(words);
                    subtitle.add_css_class("lyrics-subtitle");
                    appearance.format_line(&subtitle, false, voice.alternate);
                    content.append(&subtitle);
                }
                let reveal = gtk::Revealer::builder()
                    .transition_type(gtk::RevealerTransitionType::SlideDown)
                    .transition_duration(180)
                    .reveal_child(appearance.show_background)
                    .child(&content)
                    .build();
                container.append(&reveal);
                BackingVocal { label, ink, reveal, glyph_ends: voice.glyph_ends(), paint: Cell::new(None) }
            });
            let row = LyricRow {
                line,
                label,
                ink,
                subtitle,
                translation: RefCell::default(),
                container,
                glyph_ends,
                backing,
                phase: Cell::new("karaoke-future"),
                paint: Cell::new(None),
            };
            if appearance.source_translation && let Some(words) = &row.line.translated {
                row.set_translation(words, appearance);
            }
            rows.push(row);
        }
    }

    pub(super) fn bind(
        &self, test_generation: u64, position: impl Fn() -> f64 + 'static,
        can_follow: impl Fn() -> bool + 'static, playing: impl Fn() -> bool + 'static,
        offset: Rc<Cell<f64>>,
    ) {
        let synced = &self.rows;
        let gaps = &self.gaps;
        let lines_box = &self.line_box;
        let lyrics_box = &self.body;
        let sync = &self.sync;
        let lyrics_scroll = &self.scroll;
        let timer_lines = synced.clone();
        let timer_gaps = gaps.clone();
        let initial_anchor = self.initial_anchor.clone();
        let building_rows = self.building_rows.clone();
        let entrance = self.entrance.clone();
        let anchor_aligned = Cell::new(false);
        let timer_box = lines_box.clone();
        let timer_container = lyrics_box.clone();
        let timer_sync = sync.clone();
        let camera = RefCell::new(super::lyric_display::LyricCamera::default());
        let playback_clock = RefCell::new(super::lyric_display::LyricClock::default());
        let stagger = Cell::new(None::<(usize, i64, f32)>);
        let previous_focus = Cell::new(None::<usize>);
        let timer_current = can_follow;
        let timer_playing = playing;
        let style = self.appearance.clone();
        let timer_offset = offset.clone();
        let document_revision = self.document_revision.clone();
        let previous_document = Cell::new(document_revision.get());
        lyrics_scroll.add_tick_callback(move |timer_scroll, clock| {
            if previous_document.replace(document_revision.get()) != document_revision.get() {
                anchor_aligned.set(false);
                previous_focus.set(None);
                stagger.set(None);
                *camera.borrow_mut() = Default::default();
                *playback_clock.borrow_mut() = Default::default();
            }
            let appearance = style.get();
            let lines = timer_lines.borrow();
            if lines.is_empty() || building_rows.get() {
                if !building_rows.get() {
                    LyricsEntrance::paint(&entrance, timer_scroll, clock.frame_time());
                }
                anchor_aligned.set(false);
                *camera.borrow_mut() = Default::default();
                return glib::ControlFlow::Continue;
            }
            let adjustment = timer_scroll.vadjustment();
            let page = adjustment.page_size();
            let anchor = page * super::lyric_display::LYRICS_ANCHOR;
            let head = anchor.ceil() as i32;
            let tail = (page - anchor).ceil() as i32;
            if page > 0. && (timer_box.margin_top() != head || timer_box.margin_bottom() != tail) {
                timer_box.set_margin_top(head);
                timer_box.set_margin_bottom(tail);
                if initial_anchor.get() {
                    return glib::ControlFlow::Continue;
                }
            }
            let follows_track = timer_current();
            let frame = clock.frame_time();
            let playing = follows_track && timer_playing();
            let seconds = playback_clock.borrow_mut().position(position(), frame, playing);
            let now = seconds + timer_offset.get();
            let show_sync = follows_track && !timer_sync.is_active();
            if show_sync != timer_sync.is_visible() {
                timer_sync.set_visible(show_sync);
            }
            let gaps = timer_gaps.borrow();
            let preceding_gap = gaps.partition_point(|indicator| indicator.interval.start <= now)
                .checked_sub(1).and_then(|index| gaps.get(index));
            let gap = preceding_gap.filter(|indicator| now < indicator.interval.end);
            let before_next = preceding_gap.is_some_and(|indicator| now < indicator.interval.next_start);
            let current = if seconds.is_finite() && seconds >= 0.0 && !before_next {
                active_line(&lines, now, appearance.real_timing)
            } else {
                None
            };
            let motion =
                gtk::Settings::default().is_some_and(|settings| settings.is_gtk_enable_animations());
            use super::lyric_display::CameraMotion;
            let camera_motion = if motion { appearance.camera } else { CameraMotion::Instant };
            for indicator in gaps.iter() {
                indicator.update(now, frame, playing, motion && !initial_anchor.get());
            }
            if test_generation != 0 {
                update_test_state(test_generation, |state| {
                    state["focus_index"] = serde_json::json!(next_focus_index(&lines, current, now));
                    state["active_index"] = serde_json::json!(current);
                    state["gap_visible"] = serde_json::json!(gap.is_some_and(|gap| gap.widget.is_visible()));
                    state["gap_painted"] = serde_json::json!(gap.is_some_and(|gap| gap.is_painted()));
                    state["position"] = serde_json::json!(seconds.is_finite().then_some(seconds));
                    state["offset"] = serde_json::json!(timer_offset.get());
                    state["follow"] = serde_json::json!(timer_sync.is_active());
                    state["sync_visible"] = serde_json::json!(timer_sync.is_mapped());
                    state["scroll"] = serde_json::json!(timer_scroll.vadjustment().value());
                    state["rows_visible"] = serde_json::json!(!initial_anchor.get());
                    state["viewport_width"] = serde_json::json!(timer_scroll.width());
                    state["lyric_column_width"] = serde_json::json!(timer_container.width());
                    if let Some(window) = timer_scroll.root().and_downcast::<gtk::Window>() {
                        let rect = |widget: &gtk::Widget| {
                            widget.compute_bounds(&window).map(|b| (b.x(), b.y(), b.width(), b.height()))
                        };
                        state["viewport_rect"] = serde_json::json!(rect(timer_scroll.upcast_ref()));
                        let scrollbar = timer_scroll.vscrollbar();
                        state["scrollbar_rect"] = serde_json::json!(rect(&scrollbar));
                        state["scrollbar_dragging"] = serde_json::json!(
                            scrollbar.first_child().is_some_and(|range| range.has_css_class("dragging"))
                        );
                        state["sync_rect"] = serde_json::json!(timer_sync.is_mapped()
                            .then(|| rect(timer_sync.upcast_ref())).flatten());
                    }
                });
            }
            let focus_index = next_focus_index(&lines, current, now);
            let focused = gap.map(|gap| gap.widget.upcast_ref::<gtk::Widget>())
                .or_else(|| focus_index.map(|index| lines[index].label.upcast_ref::<gtk::Widget>()));
            let auto_follow = follows_track && timer_sync.is_active();
            let target = if auto_follow {
                // While the ring folds, its following row is already moving towards the
                // anchor through layout. Follow where that row will finish.
                let collapsing_height = preceding_gap.filter(|indicator| {
                    gap.is_none() && focus_index == Some(indicator.interval.before_line)
                        && indicator.widget.is_visible()
                }).map_or(0., |indicator| f64::from(indicator.widget.height()));
                focused.and_then(|widget| {
                    focus_target(&adjustment, widget, &timer_container, anchor + collapsing_height)
                })
            } else {
                None
            };
            let value = adjustment.value();
            let needs_alignment = initial_anchor.get() && auto_follow && seconds.is_finite();
            if needs_alignment {
                let Some(target) = target else {
                    return glib::ControlFlow::Continue;
                };
                // GTK allocates the scrolling child in whole pixels.
                if (target - value).abs() > 1. {
                    anchor_aligned.set(false);
                    adjustment.set_value(target.round().clamp(adjustment.lower(),
                        (adjustment.upper() - page).max(adjustment.lower())));
                    return glib::ControlFlow::Continue;
                }
            }
            let ready_to_show = !needs_alignment || anchor_aligned.replace(true);
            if ready_to_show {
                LyricsEntrance::paint(&entrance, timer_scroll, frame);
                if timer_box.opacity() < 1. {
                    timer_box.set_opacity(1.);
                }
                if initial_anchor.replace(false) {
                    *camera.borrow_mut() = Default::default();
                }
            }
            let old_focus = previous_focus.replace(focus_index);
            if auto_follow && playing && camera_motion == CameraMotion::Expressive
                && gap.is_none()
                && let (Some(old), Some(next)) = (old_focus, focus_index)
                && old.abs_diff(next) == 1
            {
                stagger.set(Some((next, frame, if next > old { 1. } else { -1. })));
            } else if !auto_follow || !playing || camera_motion != CameraMotion::Expressive || gap.is_some() {
                stagger.set(None);
            }
            let blur_anchor = if auto_follow {
                anchor
            } else {
                focused.and_then(|widget| widget.compute_bounds(timer_scroll))
                    .map_or(anchor, |bounds| f64::from(bounds.y() + bounds.height() / 2.))
            };
            let blur_anchor = blur_anchor.clamp(0., page);
            let mut max_blur = 0.0f64;
            for (i, row) in lines.iter().enumerate() {
                // Offscreen rows need their geometry but no glyph or blur updates.
                let bounds = row.container.compute_bounds(timer_scroll);
                let nearby = bounds.as_ref().is_some_and(|bounds| {
                    f64::from(bounds.y()) < page + 48. && bounds.y() + bounds.height() > -48.
                });
                if !nearby && Some(i) != focus_index {
                    continue;
                }
                super::lyric_display::LyricInk::sync_wrapping(&row.label);
                let shift = stagger.get().map_or(0., |(at, start, direction)| {
                    let distance = at.abs_diff(i);
                    if !(1..=5).contains(&distance) {
                        return 0.;
                    }
                    let time = (frame - start) as f32 / 1_000_000. - distance as f32 * 0.024;
                    let phase = (time / 0.48).clamp(0., 1.);
                    direction * (2.5 + distance as f32 * 0.6)
                        * (phase * std::f32::consts::PI).sin().powi(2)
                });
                row.container.set_shift(shift, camera_motion == CameraMotion::Expressive && auto_follow);
                let is_current = Some(i) == current;
                let is_active = is_current || !before_next && appearance.real_timing
                    && row.line.seconds <= now && row.line.timed_end().is_some_and(|end| now < end);
                let phase = if is_active {
                    "karaoke-active"
                } else if row.line.seconds <= now {
                    "karaoke-past"
                } else {
                    "karaoke-future"
                };
                let previous = row.phase.replace(phase);
                if previous != phase {
                    row.label.remove_css_class(previous);
                    row.label.add_css_class(phase);
                    appearance.format_line(&row.label, is_active, row.line.alternate);
                    if let Some(translation) = row.translation.borrow().as_ref() {
                        appearance.format_line(translation, is_active, row.line.alternate);
                        translation.set_opacity(if is_active { 1. } else { 0.52 });
                    }
                    if let Some(subtitle) = &row.subtitle {
                        appearance.format_line(subtitle, is_active, row.line.alternate);
                        subtitle.set_opacity(if is_active { 1. } else { 0.52 });
                    }
                    row.ink.paint(None, &row.glyph_ends, motion);
                    row.paint.set(None);
                }
                let blur = if appearance.soft_focus && !is_active && page > 0. {
                    row.label.compute_bounds(timer_scroll).map_or(0., |bounds| {
                        let center = f64::from(bounds.y() + bounds.height() / 2.);
                        let clear = f64::from(bounds.height()) * 0.55;
                        let fraction = ((center - blur_anchor).abs() - clear).max(0.) / (page * 0.43);
                        (32. * fraction.min(1.).powf(1.25)).round() / 4.
                    })
                } else {
                    0.
                };
                let previous_blur = row.container.blur();
                let blur = if motion && !is_active && (blur - previous_blur).abs() > 0.12 {
                    previous_blur + (blur - previous_blur) * 0.24
                } else {
                    blur
                };
                row.container.set_blur(blur);
                max_blur = max_blur.max(row.container.blur());
                if is_active {
                    let animation = appearance.word_animation(!row.line.timing.is_empty());
                    if animation != super::settings::LyricsStyle::None {
                        let next = (!appearance.real_timing || row.line.end.is_none())
                            .then(|| lines.get(i + 1).map(|next| next.line.seconds)).flatten();
                        let paint = row.line.paint(&row.glyph_ends, now, next, animation, motion);
                        if row.paint.replace(Some(paint)) != Some(paint) {
                            row.ink.paint(Some(paint), &row.glyph_ends, motion);
                            if is_current {
                                update_test_state(test_generation, |test| {
                                    test["highlight_glyph"] = serde_json::json!(paint.count);
                                    test["highlight_step"] = serde_json::json!(paint.step);
                                });
                            }
                        }
                    }
                }
                if let (Some(voice), Some(backing)) = (&row.backing, &row.line.backing) {
                    if voice.reveal.reveals_child() {
                        super::lyric_display::LyricInk::sync_wrapping(&voice.label);
                    }
                    let end = backing.timed_end().or_else(|| row.line.timed_end())
                        .or_else(|| lines.get(i + 1).map(|row| row.line.seconds))
                        .unwrap_or(backing.seconds + 4.);
                    let singing = (backing.seconds..end).contains(&now);
                    voice.reveal.set_reveal_child(appearance.show_background || is_active || singing);
                    let style = appearance.word_animation(!backing.timing.is_empty());
                    let paint = (singing && style != super::settings::LyricsStyle::None).then(|| {
                        backing.paint(&voice.glyph_ends, now, Some(end), style, motion)
                    });
                    if voice.paint.replace(paint) != paint {
                        voice.ink.paint(paint, &voice.glyph_ends, motion);
                    }
                    voice.label.set_opacity(if singing { 1. } else { 0.52 });
                    if i == 0 && test_generation != 0 {
                        update_test_state(test_generation, |state| {
                            state["backing_active"] = serde_json::json!(singing);
                            state["backing_highlight"] = serde_json::json!(voice.paint.get().is_some());
                        });
                    }
                }
            }
            let cue_spacing = focus_index.and_then(|index| {
                let next = lines.get(index + 1)?;
                Some(next.line.seconds - lines[index].line.seconds)
            }).unwrap_or(1.);
            let next = camera.borrow_mut().follow(value, target, frame, camera_motion, cue_spacing);
            if (next - value).abs() > 0.01 {
                adjustment.set_value(next);
            }
            if test_generation != 0 {
                update_test_state(test_generation, |state| {
                    state["max_blur"] = serde_json::json!(max_blur);
                    state["rows_opacity"] = serde_json::json!(timer_box.opacity() * timer_scroll.opacity());
                    state["focus_screen_y"] = serde_json::json!(focused.and_then(|focus| {
                        focus.compute_bounds(timer_scroll).map(|b| b.y() + b.height() / 2.)
                    }));
                    state["focus_scroll_target"] = serde_json::json!(target);
                    state["viewport_anchor"] = serde_json::json!(anchor);
                    state["focus_wrapped"] = serde_json::json!(focus_index.is_some_and(|index| {
                        lines[index].label.has_css_class("lyrics-wrapped")
                    }));
                    state["neighbor_gap"] = serde_json::json!(focus_index.and_then(|index| {
                        let before = index.checked_sub(1).unwrap_or(index);
                        let after = before + 1;
                        let earlier = lines.get(before)?.container.compute_bounds(&timer_box)?;
                        let later = lines.get(after)?.container.compute_bounds(&timer_box)?;
                        Some(later.y() - earlier.y() - earlier.height())
                    }));
                    state["gap_height"] = serde_json::json!(preceding_gap.map_or(0, |gap| {
                        if gap.widget.is_visible() { gap.widget.height() } else { 0 }
                    }));
                });
            }
            glib::ControlFlow::Continue
        });

        let scroll = lyrics_scroll.downgrade();
        sync.connect_toggled(move |sync| {
            if sync.is_active() && sync.has_focus()
                && let Some(scroll) = scroll.upgrade()
            {
                scroll.grab_focus();
            }
        });
    }
}


pub fn show(
    parent: &gtk::ApplicationWindow,
    api: Api,
    track: Track,
    position: impl Fn() -> f64 + 'static,
    seek: impl Fn(f64) + 'static,
    track_reader: Option<TrackReader>,
    info_first: bool,
    navigation: Option<(Rc<dyn Fn()>, Rc<dyn Fn()>)>,
    working_lyrics: Option<Rc<super::lyric_sources::Match>>,
) -> Rc<super::viewer::Reader> {
    let artist_only = track.title.trim().is_empty()
        && track
            .album_title
            .as_deref()
            .is_none_or(|s| s.trim().is_empty());
    let album_only = track.title.trim().is_empty() && !artist_only;
    let heading_label = if artist_only {
        "Об исполнителе"
    } else if album_only {
        "Об альбоме"
    } else {
        "О треке"
    };
    let test_generation = if std::env::var_os("HOMEMUSIC_TEST").is_some() {
        let generation = TEST_GENERATION.with(|counter| {
            let next = counter.get().wrapping_add(1).max(1);
            counter.set(next);
            next
        });
        TEST_STATE.with(|state| *state.borrow_mut() = serde_json::json!({
            "title": if artist_only { &track.artist } else if album_only { track.album_title.as_deref().unwrap_or("") } else { &track.title },
            "synced": false, "line_count": 0, "active_index": null, "position": null
        }));
        generation
    } else {
        0
    };
    let reader = super::viewer::Reader::new(parent, heading_label, (848, 680));
    let root = super::vbox(16);
    root.set_margin_top(24);
    root.set_margin_bottom(24);
    let header = super::hbox(8);
    let header_title = super::label(heading_label, "overline");
    header_title.set_hexpand(true);
    header.append(&header_title);
    let close = reader.controls(&header);
    root.append(&header);

    let identity = super::vbox(6);
    let heading = super::label(if artist_only {
        &track.artist
    } else if album_only {
        track.album_title.as_deref().unwrap_or("Альбом")
    } else {
        &track.title
    }, "reader-title");
    heading.set_wrap(true);
    heading.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    heading.set_lines(2);
    heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let (artist_action, album_action) = navigation.unzip();
    let bind = |title: &gtk::Label, name: &str, action: Rc<dyn Fn()>| {
        title.set_widget_name(name);
        super::search::set_link_enabled(title, true);
        let reader = reader.clone();
        super::search::bind_link(title, move || {
            reader.close();
            action();
        });
    };
    if let Some(action) = album_action.clone() {
        bind(&heading, "reader-track-title", action);
    }
    identity.append(&heading);
    let byline = super::hbox(8);
    byline.add_css_class("reader-byline");
    let artist = (!artist_only && !track.artist.trim().is_empty()).then_some(track.artist.as_str());
    let album = (!album_only).then_some(track.album_title.as_deref()).flatten()
        .filter(|album| !album.trim().is_empty());
    for (caption, name, action) in [
        (artist.map(str::to_owned), "reader-track-artist", artist_action),
        (album.map(str::to_owned), "reader-track-album", album_action),
    ] {
        let Some(caption) = caption else { continue };
        if byline.first_child().is_some() {
            byline.append(&super::metadata_dot());
        }
        let title = super::label(&caption, "");
        title.set_single_line_mode(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if let Some(action) = action {
            bind(&title, name, action);
        }
        byline.append(&title);
    }
    if byline.first_child().is_some() {
        identity.append(&byline);
    }
    root.append(&identity);
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_widget_name("track-reader-stack");
    if test_generation != 0 {
        stack.connect_visible_child_name_notify(move |stack| {
            update_test_state(test_generation, |state| {
                state["tab"] = serde_json::json!(stack.visible_child_name().as_deref());
            });
        });
    }
    stack.set_transition_type(
        if gtk::Settings::default().is_some_and(|settings| settings.is_gtk_enable_animations()) {
            gtk::StackTransitionType::SlideLeftRight
        } else {
            gtk::StackTransitionType::None
        },
    );
    let motion = crate::config::preference("motion_mode").as_u64().unwrap_or(1);
    stack.set_transition_duration(if motion == 2 { 260 } else { 180 });
    let toolbar = super::hbox(8);
    toolbar.set_widget_name("track-reader-tabs");
    let tabs = super::hbox(2);
    tabs.add_css_class("panel-tabs");
    tabs.set_hexpand(true);
    toolbar.append(&tabs);
    let mut previous: Option<gtk::ToggleButton> = None;
    for (name, title, icon) in [
        ("lyrics", "Текст песни", "lyrics-text-symbolic"),
        ("info", "Информация", "text-x-generic-symbolic"),
        ("sources", "Источники аудио", "audio-volume-high-symbolic"),
    ] {
        if (name == "lyrics" && (album_only || artist_only)) || (name == "sources" && track_reader.is_none()) {
            continue;
        }
        let tab = gtk::ToggleButton::new();
        let content = super::hbox(8);
        content.append(&super::icon_widget(icon));
        content.append(&super::label(title, ""));
        tab.set_child(Some(&content));
        tab.set_widget_name(&format!("reader-tab-{name}"));
        if let Some(previous) = &previous {
            tab.set_group(Some(previous));
        }
        previous = Some(tab.clone());
        let target = stack.downgrade();
        tab.connect_toggled(move |tab| {
            if tab.is_active() && let Some(stack) = target.upgrade() {
                stack.set_visible_child_name(name);
            }
        });
        let toggle = tab.downgrade();
        stack.connect_visible_child_name_notify(move |stack| {
            if let Some(tab) = toggle.upgrade() {
                tab.set_active(stack.visible_child_name().as_deref() == Some(name));
            }
        });
        tabs.append(&tab);
    }
    let switch_track = super::button("Перейти к текущему треку", Some("go-jump-symbolic"), "tonal");
    switch_track.set_widget_name("reader-follow-track");
    switch_track.set_visible(false);
    switch_track.set_halign(gtk::Align::End);
    header.insert_child_after(&switch_track, Some(&header_title));
    for section in [&header, &identity, &toolbar] {
        section.set_margin_start(24);
        section.set_margin_end(24);
    }
    root.append(&toolbar);
    root.append(&stack);

    let mut provider_options = vec!["Автоматически"];
    provider_options.extend(super::lyric_sources::PROVIDERS.iter().map(|(name, _, _)| *name));
    let saved_provider = preferred_lyrics_provider(&track).map_or(0, |provider| provider as u32 + 1);
    let provider_choices = super::ripple::dropdown(&provider_options);
    provider_choices.set_selected(saved_provider);
    provider_choices.set_widget_name("reader-lyrics-provider");
    provider_choices.update_property(&[gtk::accessible::Property::Label("Источник текста")]);
    provider_choices.set_halign(gtk::Align::End);
    provider_choices.set_tooltip_text(Some("Источник текста"));
    let lyrics = text("Ищем текст песни…");
    let lyrics_status = lyrics.downgrade();
    lyrics.set_widget_name("reader-lyrics-status");
    lyrics.add_css_class("title-3");
    let appearance = super::settings::LyricsAppearance::current();
    let offset = Rc::new(Cell::new(appearance.offset_seconds + track_lyrics_offset(&track)));
    let surface = LyricsSurface::new(appearance);
    let lyrics_box = &surface.body;
    lyrics_box.append(&lyrics);
    let plain_lyrics = text("");
    plain_lyrics.add_css_class("plain-lyrics");
    appearance.format_label(&plain_lyrics);
    plain_lyrics.set_visible(false);
    lyrics_box.append(&plain_lyrics);
    let plain_translation = text("");
    plain_translation.add_css_class("lyrics-subtitle");
    appearance.format_label(&plain_translation);
    plain_translation.set_visible(false);
    lyrics_box.append(&plain_translation);
    let source = gtk::LinkButton::with_label("", "");
    source.set_widget_name("reader-lyrics-link");
    source.set_visible(false);
    if let Some(label) = source.child().and_downcast::<gtk::Label>() {
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    }
    let source_name = super::label("", "muted");
    source_name.set_visible(false);
    let retry = super::icon_button("view-refresh-symbolic", "Повторить загрузку текста", "flat");
    retry.set_widget_name("reader-lyrics-retry");
    retry.set_visible(false);
    let provider_row = super::hbox(8);
    provider_row.set_widget_name("reader-lyrics-toolbar");
    provider_row.add_css_class("reader-lyrics-toolbar");
    provider_row.append(&super::label("Источник текста", "muted"));
    provider_row.append(&provider_choices);
    provider_row.append(&source);
    source_name.set_hexpand(true);
    source_name.set_xalign(0.);
    provider_row.append(&source_name);
    let spacer = super::hbox(0);
    spacer.set_hexpand(true);
    provider_row.append(&spacer);
    provider_row.append(&retry);
    let editor = (!track.reference.is_empty()).then(LyricsEditor::new);
    if let Some(editor) = &editor {
        provider_row.append(&editor.toggle);
    }
    let lyrics_actions = (!album_only && !artist_only).then(|| {
        let menu = gtk::MenuButton::builder().icon_name("view-more-symbolic").build();
        menu.add_css_class("flat");
        menu.set_widget_name("reader-lyrics-actions");
        menu.set_tooltip_text(Some("Действия с текстом"));
        let popover = gtk::Popover::new();
        let items = super::vbox(4);
        items.set_margin_top(6);
        items.set_margin_bottom(6);
        items.set_margin_start(6);
        items.set_margin_end(6);
        let copy = super::button("Копировать текст", Some("edit-copy-symbolic"), "flat");
        copy.set_widget_name("reader-lyrics-copy");
        copy.set_sensitive(false);
        let refetch = super::button("Обновить текст", Some("view-refresh-symbolic"), "flat");
        refetch.set_widget_name("reader-lyrics-refetch");
        items.append(&copy);
        items.append(&refetch);
        popover.set_child(Some(&items));
        menu.set_popover(Some(&popover));
        provider_row.append(&menu);
        (popover, copy, refetch)
    });
    let translate_button = super::button(
        "Перевести через DeepL",
        Some("preferences-desktop-locale-symbolic"),
        "tonal",
    );
    translate_button.set_visible(false);
    translate_button.set_halign(gtk::Align::Start);
    lyrics_box.append(&translate_button);
    let translation_status = text("");
    translation_status.add_css_class("lyrics-subtitle");
    translation_status.set_visible(false);
    lyrics_box.append(&translation_status);
    let status = lyrics.downgrade();
    reader.connect_expand(move |active| {
        if let Some(status) = status.upgrade() {
            let has_text = status.has_css_class("lyrics-ready");
            status.set_visible(!has_text && !(appearance.hide_status && active));
        }
    });
    source.set_halign(gtk::Align::Start);
    surface.body.reorder_child_after(&surface.line_box, Some(&lyrics));
    if !album_only && !artist_only {
        let lyrics_content = super::vbox(4);
        lyrics_content.append(&provider_row);
        if let Some(editor) = &editor {
            lyrics_content.append(&editor.revealer);
        }
        lyrics_content.append(&surface.root);
        stack.add_titled(&lyrics_content, Some("lyrics"), "Текст песни");
    }
    let current_track = track_reader.as_ref().map(|reader| reader.current.clone());
    let reload_lyrics = track_reader.as_ref().map(|reader| reader.reload_lyrics.clone());
    let show_lyrics = track_reader.as_ref().map(|reader| reader.show_lyrics.clone());
    let reference = track.reference.clone();
    let is_current = Rc::new(move || current_track.as_ref().is_some_and(|current| {
        current().is_some_and(|track| track.reference == reference)
    }));
    let follows_playback = track_reader.as_ref().map(|reader| reader.playing.clone());
    let follow = is_current.clone();
    surface.bind(
        test_generation,
        position,
        move || follow(),
        move || follows_playback.as_ref().is_some_and(|playing| playing()),
        offset.clone(),
    );
    let synced = surface.rows.clone();
    let info_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    info_box.set_margin_start(24);
    info_box.set_margin_end(24);
    let mut track_facts = TrackFacts::from_track(&track);
    let metadata = text(&track_facts.text());
    metadata.set_visible(!metadata.text().is_empty());
    metadata.set_focusable(false);
    info_box.append(&metadata);
    let tags = text("");
    tags.set_visible(false);
    info_box.append(&tags);
    let statistics = text("");
    statistics.set_widget_name("reader-statistics");
    statistics.set_visible(false);
    info_box.append(&statistics);
    let stats_link = gtk::LinkButton::with_label("https://www.last.fm", "Статистика Last.fm");
    stats_link.set_halign(gtk::Align::Start);
    stats_link.set_visible(false);
    info_box.append(&stats_link);
    let lastfm_status = text("");
    lastfm_status.add_css_class("muted");
    lastfm_status.set_widget_name("reader-lastfm-status");
    lastfm_status.set_visible(false);
    info_box.append(&lastfm_status);
    let info = text("Ищем сведения…");
    info.set_widget_name("reader-article");
    info.set_focusable(false);
    info_box.append(&info);
    let attribution = gtk::LinkButton::with_label("https://ru.wikipedia.org", "Wikipedia");
    attribution.set_halign(gtk::Align::Start);
    attribution.set_visible(false);
    info_box.append(&attribution);
    stack.add_titled(&scroll(&info_box), Some("info"), "Информация");
    if let Some(track_reader) = track_reader {
        let audio = gtk::Box::new(gtk::Orientation::Vertical, 0);
        audio.set_margin_start(24);
        audio.set_margin_end(24);
        let create = track_reader.audio.clone();
        audio.connect_map(move |audio| {
            if audio.first_child().is_none() {
                let audio = audio.downgrade();
                let create = create.clone();
                glib::idle_add_local_once(move || {
                    if let Some(audio) = audio.upgrade()
                        && audio.is_mapped() && audio.first_child().is_none()
                        && let Some(sources) = create()
                    {
                        audio.append(&sources);
                    }
                });
            }
        });
        stack.add_titled(&audio, Some("sources"), "Источники аудио");
        stack.set_visible_child_name(&track_reader.initial_tab);
        if let Some(tab) = std::iter::successors(tabs.first_child(), |child| child.next_sibling())
            .find(|tab| tab.widget_name() == format!("reader-tab-{}", track_reader.initial_tab))
            .and_downcast::<gtk::ToggleButton>()
        {
            tab.set_active(true);
        }
        let reference = track.reference.clone();
        let current = track_reader.current;
        let reader_ref = Rc::downgrade(&reader);
        let change = Rc::new(move |track, tab| {
            let Some(reader) = reader_ref.upgrade() else { return };
            let (detached, expanded) = reader.presentation();
            if detached {
                reader.close();
            }
            (track_reader.switch)(track, tab, detached, expanded);
        });
        let observed = current.clone();
        let action = change.clone();
        let active_tab = stack.downgrade();
        let button = switch_track.downgrade();
        switch_track.connect_clicked(move |_| {
            if let Some(track) = current() {
                let tab = active_tab.upgrade().and_then(|stack| stack.visible_child_name())
                    .map_or_else(|| "info".into(), |name| name.to_string());
                change(track, tab);
            }
        });
        let stack_ref = stack.downgrade();
        let last = Cell::new(0);
        let observed_at_mount = observed().map(|track| track.reference);
        let mode = crate::config::preference("track_reader_follow").as_u64().unwrap_or(1);
        let pending = Cell::new(false);
        header.add_tick_callback(move |_, clock| {
            if clock.frame_time() - last.get() < 250_000 || pending.get() {
                return glib::ControlFlow::Continue;
            }
            last.set(clock.frame_time());
            let track = observed().filter(|track| track.reference != reference);
            if let Some(button) = button.upgrade() {
                button.set_visible(mode == 1 && track.is_some());
            }
            if mode == 2 && let Some(track) = track
                && observed_at_mount.as_deref() != Some(&track.reference)
            {
                pending.set(true);
                let action = action.clone();
                let stack = stack_ref.clone();
                glib::idle_add_local_once(move || {
                    if let Some(stack) = stack.upgrade() && stack.is_mapped() {
                        let tab = stack.visible_child_name()
                            .map_or_else(|| "info".into(), |name| name.to_string());
                        action(track, tab);
                    }
                });
            }
            glib::ControlFlow::Continue
        });
    } else if info_first || album_only || artist_only {
        stack.set_visible_child_name("info");
    }

    let (tx, rx) = async_channel::bounded(4);
    let translation_mode = super::read_pref("lyrics_translation").as_u64().unwrap_or(0);
    let translation_id = Rc::new(Cell::new(0u64));
    let original_lines = Rc::new(RefCell::new(Vec::<String>::new()));
    let translation_sender = tx.clone();
    let translation_counter = translation_id.clone();
    let input = original_lines.clone();
    let status_label = translation_status.clone();
    translate_button.connect_clicked(move |button| {
        let lines = input.borrow().clone();
        if lines.is_empty() {
            return;
        }
        let id = translation_counter.get().wrapping_add(1);
        translation_counter.set(id);
        button.set_sensitive(false);
        status_label.set_text("Переводим текст…");
        status_label.set_visible(true);
        let tx = translation_sender.clone();
        let queued = reader_workers().run(move || {
            if !tx.is_closed() {
                let result = super::lyric_translation::translate(&external_agent(), &lines);
                let _ = tx.send_blocking(Event::Translation(id, result));
            }
        });
        if !queued {
            button.set_sensitive(true);
            status_label.set_text("Перевод недоступен. Повторите попытку.");
        }
    });
    let lyric_request = Rc::new(Cell::new(0u64));
    let expected_request = lyric_request.clone();
    let translate = translate_button.clone();
    let focus_control = surface.sync.downgrade();
    let retry_result = retry.clone();
    let source_loading = source.clone();
    let source_name_loading = source_name.clone();
    let close_rx = rx.clone();
    let seek: Rc<dyn Fn(f64)> = Rc::new(seek);
    let editor_result = editor.as_ref().map(|editor| (editor.toggle.downgrade(), editor.pending_text.clone()));
    let copy_text = Rc::new(RefCell::new(String::new()));
    let copy_result = lyrics_actions.as_ref().map(|(_, copy, _)| (copy.downgrade(), copy_text.clone()));
    let loading_surface = surface.clone();
    let loading_plain = (plain_lyrics.downgrade(), plain_translation.downgrade());
    let loading_translation = (translate_button.downgrade(), translation_status.downgrade(), translation_id.clone());
    let lyrics_reader = Rc::downgrade(&reader);
    glib::MainContext::default().spawn_local(async move {
        let mut info_ready = false;
        let mut displayed_lyrics = None;
        while let Ok(event) = rx.recv().await {
            let event = match event {
                Event::CachedInfo(info) if !info_ready => Event::Info(Ok(info)),
                Event::CachedInfo(_) | Event::Info(Err(_)) if info_ready => continue,
                other => other,
            };
            match event {
                Event::Lyrics(id, result, versions) if id == expected_request.get() => {
                    let document = result.as_ref().ok().and_then(|found| LyricDocument::from_lyrics(&found.lyrics));
                    // A late provider result updates the disk cache. Rebuilding an already
                    // synced view would hide its rows while the camera is initialized again.
                    if !LyricDocument::should_show(displayed_lyrics, id, document) {
                        continue;
                    }
                    if let Some(show) = &show_lyrics {
                        show(result.as_ref().ok().filter(|_| document.is_some()).cloned());
                    }
                    if let Some((button, copied)) = &copy_result {
                        let text = result.as_ref().ok().map_or_else(String::new, |found| {
                            match &found.lyrics {
                                Lyrics::Synced(lines) => lines.iter()
                                    .filter_map(|line| (!line.words.trim().is_empty()).then_some(line.words.as_str()))
                                    .collect::<Vec<_>>().join("\n"),
                                Lyrics::Plain(text) => text.clone(),
                                Lyrics::Notice(_) => String::new(),
                            }
                        });
                        if let Some(button) = button.upgrade() {
                            button.set_sensitive(!text.is_empty());
                        }
                        copied.replace(text);
                    }
                    if let Some((toggle, pending)) = &editor_result && let Some(toggle) = toggle.upgrade() {
                        toggle.set_sensitive(true);
                        if !toggle.is_active() {
                            pending.replace(Some(result.as_ref().ok().map_or_else(String::new, |found| {
                                found.raw_ttml.clone().unwrap_or_else(|| lyrics_for_editing(&found.lyrics))
                            })));
                        }
                    }
                    surface.clear();
                    plain_lyrics.set_visible(false);
                    plain_translation.set_visible(false);
                    translate.set_visible(false);
                    translate.set_sensitive(true);
                    translation_status.set_visible(false);
                    translation_id.set(translation_id.get().wrapping_add(1));
                    original_lines.borrow_mut().clear();
                    update_test_state(test_generation, |state| {
                        state["synced"] = Value::Bool(false);
                        state["line_count"] = serde_json::json!(0);
                        state["active_index"] = Value::Null;
                        state["focus_index"] = Value::Null;
                    });
                    let has_timing = matches!(&result, Ok(found) if matches!(&found.lyrics, Lyrics::Synced(lines) if !lines.is_empty()));
                    if let Some(button) = focus_control.upgrade() {
                        button.set_visible(has_timing && is_current() && !button.is_active());
                    }
                    retry_result.set_visible(!matches!(&result, Ok(found)
                        if matches!(&found.lyrics, Lyrics::Synced(_) | Lyrics::Plain(_))));
                    source.set_visible(false);
                    source_name.set_visible(false);
                    let result = result.map(|found| {
                        if let Some(provider) = found.source.as_ref()
                            && let Some(name) = provider.name()
                        {
                            if let Some(url) = provider.link() {
                                source.set_uri(url);
                                source.set_label(name);
                                source.set_visible(true);
                            } else {
                                source_name.set_text(name);
                                source_name.set_visible(true);
                            }
                        }
                        found.lyrics
                    });
                    let mode = lyrics_reader.upgrade().map_or(0, |reader| reader.motion());
                    match result {
                        Ok(Lyrics::Synced(lines)) => {
                            update_test_state(test_generation, |state| {
                                state["synced"] = Value::Bool(true);
                                state["line_count"] = serde_json::json!(lines.len());
                            });
                            *original_lines.borrow_mut() =
                                lines.iter().map(|line| line.words.clone()).collect();
                            surface.prepare_opening(is_current(), mode);
                            const FIRST_BATCH: usize = 6;
                            // Yield between batches even for short synced documents with word timing.
                            surface.building_rows.set(true);
                            surface.line_box.set_opacity(0.);
                            surface.set_opening_insets();
                            let mut gaps = super::lyric_display::lyric_gaps(&lines).into_iter().peekable();
                            let mut remaining = lines.into_iter().enumerate();
                            let mut batch = FIRST_BATCH;
                            while remaining.len() > 0 {
                                surface.populate_rows(remaining.by_ref().take(batch), &mut gaps,
                                    &versions, &seek, &offset, test_generation);
                                if remaining.len() > 0 {
                                    glib::timeout_future(Duration::from_millis(12)).await;
                                }
                                if rx.is_closed() { return; }
                                if id != expected_request.get() { break; }
                                batch = if remaining.len() > 24 { 16 } else { FIRST_BATCH };
                            }
                            if id != expected_request.get() {
                                surface.clear();
                                continue;
                            }
                            surface.building_rows.set(false);
                        }
                        Ok(Lyrics::Plain(words)) => {
                            update_test_state(test_generation, |state| {
                                state["synced"] = Value::Bool(false);
                                state["line_count"] = serde_json::json!(words.lines().count());
                            });
                            *original_lines.borrow_mut() =
                                words.lines().map(str::to_owned).collect();
                            let text = if versions.is_empty() {
                                words
                            } else {
                                words
                                    .lines()
                                    .zip(versions.iter().map(|line| line.text.as_str()))
                                    .map(|(original, romanized)| {
                                        if original == romanized || romanized.is_empty() {
                                            original.to_string()
                                        } else if appearance.romanize_main {
                                            format!("{romanized}\n{original}")
                                        } else {
                                            format!("{original}\n{romanized}")
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            };
                            surface.prepare_opening(false, mode);
                            if surface.entrance.get().is_some() {
                                surface.scroll.set_opacity(0.);
                            }
                            plain_lyrics.set_text(&text);
                            plain_lyrics.set_visible(true);
                        }
                        Ok(Lyrics::Notice(message)) | Err(message) => lyrics.set_text(&message),
                    }
                    if !original_lines.borrow().is_empty() {
                        lyrics.add_css_class("lyrics-ready");
                        lyrics.set_visible(false);
                    }
                    displayed_lyrics = document.map(|document| (id, document));
                    let can_translate =
                        translation_mode != 0 && !original_lines.borrow().is_empty();
                    translate.set_visible(can_translate);
                    if can_translate && translation_mode == 2 {
                        translate.emit_clicked();
                    }
                }
                Event::Lyrics(..) => {}
                Event::Translation(id, result) if id == translation_id.get() => {
                    translate.set_sensitive(true);
                    match result {
                        Ok(lines) => {
                            let rows = synced.borrow();
                            if rows.is_empty() {
                                plain_translation.set_text(&lines.join("\n"));
                                plain_translation.set_visible(true);
                            } else {
                                for (row, words) in rows.iter().zip(lines) {
                                    row.set_translation(&words, appearance);
                                }
                            }
                            translation_status.set_text("Перевод DeepL");
                        }
                        Err(error) => translation_status.set_text(&error),
                    }
                }
                Event::Translation(..) => {}
                Event::Metadata(mut facts) => {
                    facts.duration_s = facts.duration_s.or(track_facts.duration_s);
                    track_facts = facts;
                    update_metadata(&metadata, &track_facts);
                }
                Event::LastFm(entry) => {
                    if track_facts.duration_s.is_none() {
                        track_facts.duration_s = entry.duration_s;
                        update_metadata(&metadata, &track_facts);
                    }
                    show_lastfm(&tags, &statistics, &stats_link, &entry.tags, entry.published.as_deref(), entry.stats.as_ref());
                }
                Event::LastFmStatus(failure) => {
                    lastfm_status.set_text(failure.status());
                    lastfm_status.set_visible(true);
                }
                Event::YoutubeViews(url, count) => {
                    statistics.set_text(&format!("Просмотры на YouTube: {}", lastfm::grouped(count)));
                    statistics.set_visible(true);
                    stats_link.set_uri(&url);
                    stats_link.set_label("Открыть на YouTube");
                    stats_link.set_visible(true);
                }
                Event::CachedInfo(_) => (),
                Event::Info(result) => match result {
                    Ok(result) => {
                        info_ready = true;
                        info.set_text(&result.text);
                        show_lastfm(&tags, &statistics, &stats_link, &result.tags, result.published.as_deref(), result.stats.as_ref());
                        info.select_region(0, 0);
                        if let Some((title, url)) = result.source {
                            let provider = if lastfm::public_url(&url).is_some() {
                                "Last.fm"
                            } else {
                                "Wikipedia"
                            };
                            attribution.set_uri(&url);
                            attribution.set_label(&format!("{provider}: {title}"));
                            attribution.set_visible(true);
                        }
                    }
                    Err(error) => info.set_text(&error),
                },
            }
        }
    });
    let request = {
        let track = track.clone();
        let tx = tx.clone();
        let request_api = api.clone();
        let loading = lyrics_status;
        let retry = retry.downgrade();
        let source = source_loading.downgrade();
        let source_name = source_name_loading.downgrade();
        let pencil = editor.as_ref().map(|editor| editor.toggle.downgrade());
        Rc::new(move |provider: u32, mode: LyricsRequest| {
            let Some(status) = loading.upgrade() else { return };
            let id = lyric_request.get().wrapping_add(1);
            lyric_request.set(id);
            loading_surface.clear();
            for label in [&loading_plain.0, &loading_plain.1, &loading_translation.1] {
                if let Some(label) = label.upgrade() { label.set_visible(false); }
            }
            if let Some(button) = loading_translation.0.upgrade() { button.set_visible(false); }
            loading_translation.2.set(loading_translation.2.get().wrapping_add(1));
            status.set_text("Ищем текст песни…");
            status.remove_css_class("lyrics-ready");
            status.set_visible(true);
            if let Some(retry) = retry.upgrade() {
                retry.set_visible(false);
            }
            if let Some(source) = source.upgrade() {
                source.set_visible(false);
            }
            if let Some(source_name) = source_name.upgrade() {
                source_name.set_visible(false);
            }
            if let Some(pencil) = pencil.as_ref().and_then(|pencil| pencil.upgrade())
                && !pencil.is_active()
            {
                pencil.set_sensitive(false);
            }
            let track = track.clone();
            let tx = tx.clone();
            let store = super::metadata_disk::Store::new(&request_api);
            let working_lyrics = working_lyrics.as_deref().cloned();
            let failure = tx.clone();
            let queue_request = move || {
                let local = (mode == LyricsRequest::Open && provider == 0)
                    .then(|| custom_lyrics(&track).or_else(|| saved_lyrics(&track))).flatten();
                let disk_result = local.clone().or_else(|| {
                    if mode == LyricsRequest::Open {
                        store.as_ref().and_then(|store| store.read(&super::metadata_disk::track_key(&track, "lyrics")))
                            .or(working_lyrics)
                            .filter(|found| provider == 0 || found.source.as_ref()
                                .is_some_and(|source| source.provider + 1 == provider as usize))
                    } else {
                        None
                    }
                });
                let refresh = disk_result.is_some() && local.is_none();
                if let Some(found) = &disk_result {
                    let _ = tx.send_blocking(lyrics_event(id, Ok(found.clone()), appearance, &track));
                    if local.is_some() {
                        return;
                    }
                }
                let fallback = tx.clone();
                if !reader_workers().run(move || {
                    if tx.is_closed() { return; }
                    let agent = external_agent();
                    let mut visible = disk_result;
                    let manually_selected = (1..=super::lyric_sources::PROVIDERS.len() as u32).contains(&provider);
                    let mut publish = |found: &super::lyric_sources::Match| {
                        if visible.as_ref() != Some(found) {
                            let _ = tx.send_blocking(lyrics_event(id, Ok(found.clone()), appearance, &track));
                            visible = Some(found.clone());
                        }
                    };
                    let result = if manually_selected {
                        super::lyric_sources::lookup_one(&agent, &track, provider as usize - 1)
                            .or_else(|error| {
                                (mode == LyricsRequest::Open).then(|| custom_lyrics(&track).or_else(|| saved_lyrics(&track)))
                                    .flatten().ok_or(error)
                            })
                    } else if mode == LyricsRequest::Refetch || refresh {
                        search_lyrics(&agent, &track, &mut publish)
                    } else {
                        fetch_lyrics_with_updates(&agent, &track, &mut publish)
                    };
                    match result {
                        Ok(found) if matches!(found.lyrics, Lyrics::Plain(_) | Lyrics::Synced(_)) => {
                            if !manually_selected && found.source.is_some() && let Some(store) = &store {
                                store.write(&super::metadata_disk::track_key(&track, "lyrics"), &found);
                            }
                            publish(&found);
                        }
                        result if visible.is_none() => {
                            let _ = tx.send_blocking(lyrics_event(id, result, appearance, &track));
                        }
                        _ => (),
                    }
                }) {
                    let _ = fallback.try_send(Event::Lyrics(id, Err("Поиск текста занят. Повторите попытку.".into()), vec![]));
                }
            };
            let queued = super::metadata_disk::disk().run(queue_request);
            if !queued {
                let _ = failure.try_send(Event::Lyrics(id, Err("Поиск текста занят. Повторите попытку.".into()), vec![]));
            }
        })
    };
    let provider = provider_choices.downgrade();
    let again = request.clone();
    retry.connect_clicked(move |_| {
        if let Some(provider) = provider.upgrade() {
            again(provider.selected(), LyricsRequest::Update);
        }
    });
    let change_provider = request.clone();
    let track_for_provider = track.clone();
    provider_choices.connect_selected_notify(move |control| {
        let selection = control.selected();
        if let Err(error) = save_lyrics_provider(&track_for_provider, selection) {
            eprintln!("Не удалось сохранить источник текста: {error}");
        }
        change_provider(selection, LyricsRequest::Update);
    });
    if let Some(editor) = editor {
        let toggle = editor.toggle.downgrade();
        stack.connect_visible_child_name_notify(move |stack| {
            if stack.visible_child_name().as_deref() != Some("lyrics")
                && let Some(toggle) = toggle.upgrade()
            {
                toggle.set_active(false);
            }
        });
        editor.connect(&track, &provider_choices, request.clone(), reload_lyrics);
    }
    if let Some((popover, copy, refetch)) = lyrics_actions {
        let menu = popover.downgrade();
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&copy_text.borrow());
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
        });
        let menu = popover.downgrade();
        let provider = provider_choices.downgrade();
        let request = request.clone();
        refetch.connect_clicked(move |_| {
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
            if let Some(provider) = provider.upgrade() {
                request(provider.selected(), LyricsRequest::Refetch);
            }
        });
    }
    if !track.title.trim().is_empty() {
        let started = Rc::new(Cell::new(false));
        let schedule = move |stack: &gtk::Stack| {
            let stack = stack.downgrade();
            let request = request.clone();
            let started = started.clone();
            glib::idle_add_local_once(move || {
                if stack.upgrade().is_some_and(|stack| stack.is_mapped()
                    && stack.visible_child_name().as_deref() == Some("lyrics"))
                    && !started.replace(true)
                {
                    request(saved_provider, LyricsRequest::Open);
                }
            });
        };
        let mapped = schedule.clone();
        stack.connect_map(move |stack| mapped(stack));
        stack.connect_visible_child_name_notify(move |stack| schedule(stack));
    }
    let info_started = Cell::new(false);
    let load_info = Rc::new(move |stack: &gtk::Stack| {
        if !stack.is_mapped() || stack.visible_child_name().as_deref() != Some("info") || info_started.replace(true) {
            return;
        }
        if let Some(store) = super::metadata_disk::Store::new(&api) {
            let tx = tx.clone();
            let track = track.clone();
            let key = if artist_only { super::metadata_disk::artist_info_key(&track) }
                else { super::metadata_disk::track_key(&track, "info") };
            super::metadata_disk::disk().run(move || {
                if let Some(info) = store.read::<Info>(&key).or_else(|| saved_info(&track)) {
                    let _ = tx.send_blocking(Event::CachedInfo(info));
                }
                if let Some(value) = store.read(&super::metadata_disk::track_key(&track, "catalog"))
                    && let Some(facts) = catalog_track_facts(&track, &value)
                {
                    let _ = tx.send_blocking(Event::Metadata(facts));
                }
            });
        }
    let metadata_track = track.clone();
    let tx = tx.clone();
    let api = api.clone();
    let track = track.clone();
    let metadata_sender = tx.clone();
    if !metadata_track.title.is_empty() && !metadata_track.reference.is_empty() {
        let api = api.clone();
        reader_workers().run(move || {
            if !metadata_sender.is_closed() && let Some(facts) = catalog_facts(&api, &metadata_track) {
                let _ = metadata_sender.send_blocking(Event::Metadata(facts));
            }
        });
    }
    let failure = tx.clone();
    if !reader_workers().run(move || {
        if tx.is_closed() {
            return;
        }
        let store = super::metadata_disk::Store::new(&api);
        let agent = external_agent();
        let key = lastfm::key().filter(|_| !crate::config::test());
        if artist_only {
            let result = fetch_artist_info(&agent, &track, key.as_deref(), Some(&api), |failure| {
                let _ = tx.send_blocking(Event::LastFmStatus(failure));
            });
            if let (Ok(info), Some(store)) = (&result, &store) {
                store.write(&super::metadata_disk::artist_info_key(&track), info);
            }
            let _ = tx.send_blocking(Event::Info(result));
            return;
        }
        let recording = lastfm_recording(&agent, key.as_deref(), &track);
        let saved = saved_info(&track);
        if let Some(entry) = &recording {
            let _ = tx.send_blocking(Event::LastFm(entry.clone()));
        }
        if !track.title.trim().is_empty() && !track.artist.trim().is_empty()
            && recording.as_ref().map_or_else(
                || saved.as_ref().is_none_or(|info| info.stats.is_none()),
                |entry| entry.stats.is_none(),
            )
        {
            let tx = tx.clone();
            let track = track.clone();
            let fallback_duration = recording.as_ref().and_then(|entry| entry.duration_s);
            reader_workers().run(move || {
                if !tx.is_closed() && let Some((url, count)) = youtube_views(&api, &track, fallback_duration) {
                    let _ = tx.send_blocking(Event::YoutubeViews(url, count));
                }
            });
        }
        let result = fetch_info_with_recording(&agent, &track, key.as_deref(), recording, saved);
        if let (Ok(info), Some(store)) = (&result, &store) {
            store.write(&super::metadata_disk::track_key(&track, "info"), info);
        }
        let _ = tx.send_blocking(Event::Info(result));
    }) {
        let _ = failure.try_send(Event::Info(Err("Поиск сведений занят. Откройте окно ещё раз.".into())));
    }
    });
    let schedule = move |stack: &gtk::Stack| {
        let load = load_info.clone();
        let stack = stack.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(stack) = stack.upgrade() {
                load(&stack);
            }
        });
    };
    let mapped = schedule.clone();
    stack.connect_map(move |stack| mapped(stack));
    stack.connect_visible_child_name_notify(move |stack| schedule(stack));
    if stack.visible_child_name().as_deref() == Some("lyrics") {
        reader.pace_opening();
    }
    reader.mount(&root, &close, move || { close_rx.close(); });
    reader
}

/// Open album information, falling back to its artist if no appropriate album article exists.
pub fn show_album(parent: &gtk::ApplicationWindow, api: Api, album_title: String, artist: String) {
    show(
        parent,
        api,
        Track {
            album_title: Some(album_title),
            artist,
            ..Track::default()
        },
        || f64::NAN,
        |_| {},
        None,
        true,
        None,
        None,
    );
}

/// Open artist information without requesting song lyrics.
pub fn show_artist(parent: &gtk::ApplicationWindow, api: Api, artist: String) {
    show(
        parent,
        api,
        Track {
            artist,
            ..Track::default()
        },
        || f64::NAN,
        |_| {},
        None,
        true,
        None,
        None,
    );
}

fn text(value: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(value));
    label.set_xalign(0.0);
    label.set_yalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label
}

fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(child)
        .build()
}

struct TrackFacts {
    release: Option<String>,
    album: Option<String>,
    duration_s: Option<f64>,
    other: Vec<String>,
}

impl TrackFacts {
    fn from_track(track: &Track) -> Self {
        Self {
            release: None,
            album: track.album_title.clone().filter(|title| !title.trim().is_empty() && !track.title.trim().is_empty()),
            duration_s: valid_duration(track.duration_s),
            other: Vec::new(),
        }
    }

    fn text(&self) -> String {
        let mut lines = Vec::new();
        if let Some(date) = &self.release {
            lines.push(format!("Дата релиза: {date}"));
        }
        if let Some(album) = &self.album {
            lines.push(format!("Альбом: {album}"));
        }
        if let Some(duration) = self.duration_s {
            let seconds = duration.round() as u64;
            lines.push(format!("Длительность: {}:{:02}", seconds / 60, seconds % 60));
        }
        if !self.other.is_empty() {
            lines.push(self.other.join(" · "));
        }
        lines.join("\n")
    }
}

fn valid_duration(duration: Option<f64>) -> Option<f64> {
    duration.filter(|n| n.is_finite() && *n > 0.0)
}

fn update_metadata(label: &gtk::Label, facts: &TrackFacts) {
    let text = facts.text();
    label.set_text(&text);
    label.set_visible(!text.is_empty());
}

fn show_lastfm(tags: &gtk::Label, statistics: &gtk::Label, link: &gtk::LinkButton,
               names: &[String], published: Option<&str>, stats: Option<&lastfm::Stats>) {
    let mut facts = Vec::new();
    if !names.is_empty() {
        facts.push(format!("Теги Last.fm: {}", names.join(", ")));
    }
    if let Some(date) = published {
        facts.push(format!("Опубликовано в Last.fm: {date}"));
    }
    tags.set_text(&facts.join("\n"));
    tags.set_visible(!facts.is_empty());
    if let Some(stats) = stats {
        statistics.set_text(&stats.text());
        statistics.set_visible(true);
        if let Some(url) = lastfm::public_url(&stats.url) {
            link.set_uri(&url);
            link.set_label("Статистика Last.fm");
            link.set_visible(true);
        }
    }
}

fn catalog_facts(api: &Api, track: &Track) -> Option<TrackFacts> {
    let v = api.get_with_timeout(&format!("/api/catalog/track/{}", track.reference), Duration::from_secs(5)).ok()?;
    catalog_track_facts(track, &v)
}

fn catalog_track_facts(track: &Track, v: &Value) -> Option<TrackFacts> {
    if v["ref"] != track.reference {
        return None;
    }
    let attribute = |key: &str| v[key].as_str().map(str::trim).filter(|value| !value.is_empty());
    let mut facts = TrackFacts::from_track(track);
    facts.release = attribute("release_date").map(str::to_owned)
        .or_else(|| v["year"].as_u64().filter(|year| *year >= 1000).map(|year| year.to_string()));
    facts.album = attribute("album_title").map(str::to_owned).or(facts.album);
    facts.duration_s = facts.duration_s.or_else(|| valid_duration(v["duration_s"].as_f64()));
    if let Some(genre) = attribute("genre") {
        facts.other.push(genre.into());
    }
    if let Some(number) = v["track_no"].as_u64().filter(|n| *n > 0) {
        facts.other.push(format!("Трек {number}"));
    }
    if v["explicit"] == true {
        facts.other.push("Ненормативная лексика".into());
    }
    Some(facts)
}

fn youtube_views(api: &Api, track: &Track, fallback_duration: Option<f64>) -> Option<(String, u64)> {
    let mut params = vec![("artist", track.artist.as_str()), ("title", track.title.as_str())];
    let duration = valid_duration(track.duration_s).or(fallback_duration)
        .map(|seconds| (seconds.round() as u64).to_string());
    if let Some(duration) = duration.as_deref() {
        params.push(("duration_s", duration));
    }
    let value = api.query_with_timeout("/api/catalog/youtube-views", &params, Duration::from_secs(15)).ok()?;
    let url = value["url"].as_str()?;
    let id = url.strip_prefix("https://www.youtube.com/watch?v=")?;
    if id.len() != 11 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
        return None;
    }
    Some((url.into(), value["view_count"].as_u64()?))
}

fn is_lyric_credit(line: &str) -> bool {
    let normalized = line.trim().trim_matches(['[', ']']).to_lowercase();
    [
        "lyrics by:",
        "lyric by:",
        "written by:",
        "composer:",
        "translation by:",
        "translated by:",
        "перевод:",
        "слова:",
    ]
    .iter()
    .any(|prefix| normalized.starts_with(prefix))
}

fn is_track_header(line: &str, track: &Track) -> bool {
    let line = line.trim();
    let title = track.title.trim();
    let artist = track.artist.trim();
    !title.is_empty()
        && !artist.is_empty()
        && [
            format!("{title} - {artist}"),
            format!("{artist} - {title}"),
            format!("{title} — {artist}"),
            format!("{artist} — {title}"),
        ]
        .iter()
        .any(|header| line.eq_ignore_ascii_case(header))
}

pub(super) fn sanitize_synced_metadata(mut lines: Vec<LyricLine>, track: &Track) -> Vec<LyricLine> {
    // Only remove known credit/header forms. A line equal to the song title can
    // be a real lyric and is intentionally retained.
    while lines
        .first()
        .is_some_and(|line| is_lyric_credit(&line.words) || is_track_header(&line.words, track))
    {
        lines.remove(0);
    }
    lines
}

fn sanitize_plain_metadata(text: &str, track: &Track) -> String {
    let mut lines = text.lines();
    let mut output = Vec::new();
    while let Some(line) = lines.next() {
        if output.is_empty() && (is_lyric_credit(line) || is_track_header(line, track)) {
            continue;
        }
        output.push(line);
    }
    output.join("\n")
}

fn focus_target(
    adjustment: &gtk::Adjustment,
    line: &gtk::Widget,
    container: &gtk::Box,
    anchor: f64,
) -> Option<f64> {
    let bounds = line.compute_bounds(&container.parent()?)?;
    if adjustment.page_size() <= 0. || bounds.height() <= 0. {
        return None;
    }
    let center = f64::from(bounds.y() + bounds.height() / 2.);
    Some((center - anchor).clamp(
        adjustment.lower(),
        (adjustment.upper() - adjustment.page_size()).max(adjustment.lower()),
    ))
}

fn next_focus_index(lines: &[LyricRow], active: Option<usize>, now: f64) -> Option<usize> {
    if !now.is_finite() {
        return None;
    }
    if let Some(i) = active {
        let line = &lines[i].line;
        if !line.words.is_empty() {
            return Some(i);
        }
    }
    let next = lines.partition_point(|row| row.line.seconds <= now);
    lines.iter().enumerate().skip(next)
        .find_map(|(index, row)| (!row.line.words.is_empty()).then_some(index))
        .or(active)
        .or_else(|| lines.len().checked_sub(1))
}

fn active_line(lines: &[LyricRow], position: f64, real_timing: bool) -> Option<usize> {
    let i = lines
        .partition_point(|row| row.line.seconds <= position)
        .checked_sub(1)?;
    if real_timing && lines[i].line.timed_end().is_some_and(|end| position >= end) {
        return (0..i)
            .rev()
            .find(|j| lines[*j].line.timed_end().is_some_and(|end| position < end));
    }
    Some(i)
}

pub(super) fn saved_lyrics(track: &Track) -> Option<super::lyric_sources::Match> {
    use super::lyric_sources::Match;
    let directory = companion_directory(track);
    let found = |lyrics| {
        let source = std::fs::read(directory.join("lyrics-source.json")).ok()
            .and_then(|data| serde_json::from_slice::<super::lyric_sources::Source>(&data).ok());
        Match { lyrics, source, duration_s: None, raw_ttml: None }
    };
    if let Ok(data) = std::fs::read_to_string(directory.join("lyrics.json"))
        && let Ok(lines) = serde_json::from_str::<Vec<LyricLine>>(&data)
        && !lines.is_empty()
    {
        return Some(found(Lyrics::Synced(lines)));
    }
    if let Ok(lrc) = std::fs::read_to_string(directory.join("lyrics.lrc")) {
        let lines = parse_lrc(&lrc);
        if !lines.is_empty() {
            return Some(found(Lyrics::Synced(lines)));
        }
    }
    if let Ok(text) = std::fs::read_to_string(directory.join("lyrics.txt"))
        && !text.trim().is_empty()
    {
        return Some(found(Lyrics::Plain(text)));
    }
    None
}

const LYRIC_PROVIDER_PREF: &str = "track_lyrics_providers";
const LYRIC_OFFSET_PREF: &str = "track_lyrics_offsets";
const CUSTOM_LYRICS_PREF: &str = "track_custom_lyrics";
const MAX_CUSTOM_LYRICS_BYTES: usize = 256 * 1024;

struct LyricsEditor {
    toggle: gtk::ToggleButton,
    revealer: gtk::Revealer,
    buffer: gtk::TextBuffer,
    pending_text: Rc<RefCell<Option<String>>>,
    save: gtk::Button,
    remove: gtk::Button,
    status: gtk::Label,
}

impl LyricsEditor {
    fn new() -> Self {
        let toggle = gtk::ToggleButton::new();
        let icon = gtk::Image::from_icon_name("document-edit-symbolic");
        icon.set_pixel_size(18);
        toggle.set_child(Some(&icon));
        toggle.add_css_class("flat");
        toggle.add_css_class("reader-lyrics-edit");
        toggle.set_tooltip_text(Some("Редактировать текст"));
        toggle.update_property(&[gtk::accessible::Property::Label("Редактировать текст")]);
        toggle.set_widget_name("reader-lyrics-edit");
        let revealer = gtk::Revealer::new();
        let content = super::vbox(8);
        content.add_css_class("reader-lyrics-editor");
        let view = gtk::TextView::new();
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_widget_name("reader-lyrics-editor-text");
        view.update_property(&[gtk::accessible::Property::Label("Текст песни, LRC или TTML")]);
        let buffer = view.buffer();
        let scroller = scroll(&view);
        scroller.set_min_content_height(120);
        scroller.set_vexpand(false);
        content.append(&scroller);
        let actions = super::hbox(8);
        let save = super::button("Сохранить текст", None, "tonal");
        save.set_widget_name("reader-lyrics-save");
        let remove = super::button("Удалить свой текст", None, "flat");
        remove.set_widget_name("reader-lyrics-remove");
        let status = super::label("", "muted");
        actions.append(&save);
        actions.append(&remove);
        actions.append(&status);
        content.append(&actions);
        revealer.set_child(Some(&content));
        let weak = revealer.downgrade();
        let pending_text = Rc::new(RefCell::new(None::<String>));
        let pending = pending_text.clone();
        let editor_buffer = buffer.clone();
        toggle.connect_toggled(move |toggle| {
            if toggle.is_active() && let Some(text) = pending.take() {
                editor_buffer.set_text(&text);
            }
            if let Some(revealer) = weak.upgrade() {
                revealer.set_reveal_child(toggle.is_active());
            }
        });
        Self { toggle, revealer, buffer, pending_text, save, remove, status }
    }

    fn connect(
        &self, track: &Track, provider: &gtk::DropDown, request: Rc<dyn Fn(u32, LyricsRequest)>,
        reload: Option<Rc<dyn Fn()>>,
    ) {
        self.remove.set_visible(custom_lyrics_text(track).is_some());
        let track = track.clone();
        let toggle = self.toggle.downgrade();
        let buffer = self.buffer.clone();
        let provider = provider.downgrade();
        let status = self.status.downgrade();
        let remove = self.remove.downgrade();
        let update = Rc::new(move |delete: bool| {
            let Some(status) = status.upgrade() else { return };
            let value = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            if !delete && (value.trim().is_empty() || value.len() > MAX_CUSTOM_LYRICS_BYTES) {
                status.set_text("Введите текст песни до 256 КБ.");
                return;
            }
            if save_track_lyric_pref(CUSTOM_LYRICS_PREF, &track, (!delete).then(|| serde_json::json!(value.as_str()))).is_err() {
                status.set_text("Не удалось сохранить текст.");
                return;
            }
            if let Some(toggle) = toggle.upgrade() {
                toggle.set_active(false);
            }
            if let Some(remove) = remove.upgrade() {
                remove.set_visible(!delete);
            }
            status.set_text("");
            if let Some(provider) = provider.upgrade().filter(|provider| provider.selected() != 0) {
                provider.set_selected(0);
            } else {
                request(0, LyricsRequest::Update);
            }
            if let Some(reload) = &reload {
                reload();
            }
        });
        let save = update.clone();
        self.save.connect_clicked(move |_| save(false));
        self.remove.connect_clicked(move |_| update(true));
    }
}

fn lyrics_for_editing(lyrics: &Lyrics) -> String {
    let timestamp = |seconds: f64| {
        let millis = (seconds.max(0.) * 1000.).round() as u64;
        format!("{:02}:{:02}.{:03}", millis / 60_000, millis / 1000 % 60, millis % 1000)
    };
    match lyrics {
        Lyrics::Plain(text) => text.clone(),
        Lyrics::Notice(_) => String::new(),
        Lyrics::Synced(lines) => lines.iter().map(|line| {
            let mut text = format!("[{}]", timestamp(line.seconds));
            let mut from = 0;
            for word in &line.timing {
                let Some(segment) = line.words.get(from..word.byte_end) else { continue };
                text.push_str(&format!("<{}>{segment}", timestamp(word.begin)));
                from = word.byte_end;
            }
            if from < line.words.len() {
                text.push_str(&line.words[from..]);
            }
            if let Some(end) = line.timing.last().and_then(|word| word.end) {
                text.push_str(&format!("<{}>", timestamp(end)));
            }
            text
        }).collect::<Vec<_>>().join("\n"),
    }
}

fn custom_lyrics_text(track: &Track) -> Option<String> {
    let saved = crate::config::preference(CUSTOM_LYRICS_PREF);
    let text = saved[&track.reference].as_str()?.trim();
    (!text.is_empty() && text.len() <= MAX_CUSTOM_LYRICS_BYTES).then(|| text.to_owned())
}

pub(super) fn custom_lyrics(track: &Track) -> Option<super::lyric_sources::Match> {
    let text = custom_lyrics_text(track)?;
    let is_ttml = text.starts_with('<');
    let lines = if is_ttml {
        super::lyric_sources::parse_ttml(&text)
    } else {
        parse_lrc(&text)
    };
    let mut found = super::lyric_sources::Match::local(if lines.is_empty() {
        Lyrics::Plain(text.clone())
    } else {
        Lyrics::Synced(lines)
    });
    found.raw_ttml = (is_ttml && matches!(found.lyrics, Lyrics::Synced(_))).then_some(text);
    Some(found)
}

pub(super) fn track_lyrics_offset(track: &Track) -> f64 {
    crate::config::preference(LYRIC_OFFSET_PREF)[&track.reference].as_f64().unwrap_or(0.).clamp(-30., 30.)
}

fn save_track_lyric_pref(key: &str, track: &Track, value: Option<Value>) -> std::io::Result<()> {
    let mut saved = crate::config::preference(key).as_object().cloned().unwrap_or_default();
    if let Some(value) = value {
        saved.insert(track.reference.clone(), value);
    } else {
        saved.remove(&track.reference);
    }
    crate::config::update_settings(&[(key, Value::Object(saved))], &[])
}

pub(super) fn preferred_lyrics_provider(track: &Track) -> Option<usize> {
    let saved = crate::config::preference(LYRIC_PROVIDER_PREF);
    let name = saved[&track.reference].as_str()?;
    super::lyric_sources::PROVIDERS.iter().position(|(provider, _, _)| *provider == name)
}

fn save_lyrics_provider(track: &Track, selection: u32) -> std::io::Result<()> {
    if track.reference.is_empty() {
        return Ok(());
    }
    let mut saved = crate::config::preference(LYRIC_PROVIDER_PREF)
        .as_object().cloned().unwrap_or_default();
    if let Some((provider, _, _)) = selection.checked_sub(1)
        .and_then(|index| super::lyric_sources::PROVIDERS.get(index as usize))
    {
        saved.insert(track.reference.clone(), serde_json::json!(provider));
    } else {
        saved.remove(&track.reference);
    }
    crate::config::update_settings(&[(LYRIC_PROVIDER_PREF, Value::Object(saved))], &[])
}

pub(super) fn fetch_lyrics(
    agent: &ureq::Agent,
    track: &Track,
) -> Result<super::lyric_sources::Match, String> {
    fetch_lyrics_with_updates(agent, track, |_| {})
}

pub(super) fn fetch_lyrics_with_updates(
    agent: &ureq::Agent,
    track: &Track,
    on_improved: impl FnMut(&super::lyric_sources::Match),
) -> Result<super::lyric_sources::Match, String> {
    if let Some(provider) = preferred_lyrics_provider(track) {
        return super::lyric_sources::lookup_one(agent, track, provider)
            .or_else(|error| custom_lyrics(track).or_else(|| saved_lyrics(track)).ok_or(error));
    }
    if let Some(found) = custom_lyrics(track) {
        return Ok(found);
    }
    if let Some(found) = saved_lyrics(track) {
        return Ok(found);
    }
    search_lyrics(agent, track, on_improved)
}

fn search_lyrics(
    agent: &ureq::Agent,
    track: &Track,
    on_improved: impl FnMut(&super::lyric_sources::Match),
) -> Result<super::lyric_sources::Match, String> {
    use super::lyric_sources::Match;
    if crate::config::test() {
        return Err("В изолированной проверке доступны сохранённые тексты.".into());
    }
    if track.artist.trim().is_empty() || track.title.trim().is_empty() {
        return Ok(Match::local(Lyrics::Notice(
            "Для поиска текста нужны название песни и исполнитель.".into(),
        )));
    }
    let settings = Value::Object(crate::config::read_settings().unwrap_or_default());
    super::lyric_sources::lookup(agent, track, &settings, on_improved)
}

fn lyrics_event(
    id: u64,
    result: Result<super::lyric_sources::Match, String>,
    appearance: super::settings::LyricsAppearance,
    track: &Track,
) -> Event {
    let result = result.map(|mut found| {
        found.lyrics = sanitize_lyrics(found.lyrics, track);
        if matches!(&found.lyrics, Lyrics::Synced(lines) if lines.is_empty())
            || matches!(&found.lyrics, Lyrics::Plain(text) if text.trim().is_empty())
        {
            found.lyrics = Lyrics::Notice("В источнике нет строк песни.".into());
            found.source = None;
        }
        found
    });
    let versions = if let Ok(found) = &result
        && appearance.romanize
    {
        match &found.lyrics {
            Lyrics::Synced(lines) => romanize_synced(lines, appearance.romanize_script, appearance.romanize_main),
            Lyrics::Plain(text) => romanize(&text.lines().collect::<Vec<_>>(), appearance.romanize_script)
                .into_iter().map(|text| RomanizedLine { text, ends: Vec::new(), backing: None }).collect(),
            Lyrics::Notice(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Event::Lyrics(id, result, versions)
}

pub(super) fn sanitize_lyrics(lyrics: Lyrics, track: &Track) -> Lyrics {
    match lyrics {
        Lyrics::Synced(lines) => Lyrics::Synced(sanitize_synced_metadata(lines, track)),
        Lyrics::Plain(words) => Lyrics::Plain(sanitize_plain_metadata(&words, track)),
        notice => notice,
    }
}

pub(super) struct RomanizedLine {
    text: String,
    ends: Vec<usize>,
    backing: Option<Box<RomanizedLine>>,
}

impl LyricLine {
    fn display_romanized(&mut self, local: Option<&RomanizedLine>, main: bool) -> Option<String> {
        let text = self.romanized.take().filter(|s| !s.trim().is_empty() && *s != self.words)
            .or_else(|| local.map(|line| line.text.clone()))
            .filter(|s| !s.trim().is_empty() && *s != self.words)?;
        if !main {
            return Some(text);
        }
        if let Some(local) = local.filter(|line| line.text == text && line.ends.len() == self.timing.len()) {
            for (word, &end) in self.timing.iter_mut().zip(&local.ends) {
                word.byte_end = end;
            }
        } else {
            // A provider can use different spelling or group syllables differently.
            self.end = self.timed_end();
            self.timing.clear();
        }
        Some(std::mem::replace(&mut self.words, text))
    }

    fn timed_parts(&self) -> Option<Vec<&str>> {
        let mut start = 0;
        let mut parts = Vec::new();
        for word in &self.timing {
            let part = self.words.get(start..word.byte_end)?;
            if part.is_empty() { return None; }
            parts.push(part);
            start = word.byte_end;
        }
        (start == self.words.len()).then_some(parts)
    }
}

// Convert full lines and their timed fragments in a single ICU process. Contextual
// transliteration can change spelling, so never guess offsets from character counts.
fn romanize_synced(lines: &[LyricLine], script: usize, main: bool) -> Vec<RomanizedLine> {
    let mut input = Vec::new();
    let mut spans = Vec::new();
    for voice in lines.iter().flat_map(|line| std::iter::once(line).chain(line.backing.as_deref())) {
        let index = input.len();
        input.push(voice.words.as_str());
        if main && let Some(parts) = voice.timed_parts() {
            input.extend(parts);
        }
        spans.push(index..input.len());
    }
    let converted = romanize(&input, script);
    if converted.is_empty() {
        return Vec::new();
    }
    let mut voices = spans.into_iter().map(|span| {
        let (text, parts) = converted[span].split_first().unwrap();
        let mut ends = Vec::with_capacity(parts.len());
        if !parts.is_empty() && parts.iter().all(|part| !part.is_empty()) && parts.concat() == *text {
            let mut end = 0;
            for part in parts {
                end += part.len();
                ends.push(end);
            }
        }
        RomanizedLine { text: text.clone(), ends, backing: None }
    });
    lines.iter().map(|line| {
        let mut lead = voices.next().unwrap();
        lead.backing = line.backing.as_ref().map(|_| Box::new(voices.next().unwrap()));
        lead
    }).collect()
}

fn romanize(lines: &[&str], script: usize) -> Vec<String> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    if lines.is_empty() {
        return Vec::new();
    }
    let transform = [
        "Any-Latin",
        "Cyrillic-Latin",
        "Han-Latin",
        "Katakana-Latin; Hiragana-Latin",
        "Hangul-Latin",
        "Greek-Latin",
        "Arabic-Latin",
        "Hebrew-Latin",
    ][script];
    let Ok(mut child) = Command::new("uconv")
        .args(["-f", "UTF-8", "-t", "UTF-8", "-x", transform])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let mut stdin = child.stdin.take().expect("piped input");
    let output = std::thread::scope(|scope| {
        scope.spawn(move || {
            for line in lines {
                if writeln!(stdin, "{}", line.replace(['\n', '\r'], " ")).is_err() {
                    break;
                }
            }
        });
        child.wait_with_output()
    });
    let Ok(output) = output else {
        return Vec::new();
    };
    let Ok(text) = String::from_utf8(output.stdout) else {
        return Vec::new();
    };
    let result: Vec<_> = text.lines().map(str::to_string).collect();
    if output.status.success() && result.len() == lines.len() {
        result
    } else {
        Vec::new()
    }
}

fn lrc_timestamp(timestamp: &str) -> Option<f64> {
    let (minutes, seconds) = timestamp.split_once(':')?;
    let minutes = minutes.parse::<u32>().ok()?;
    let seconds = seconds.parse::<f64>().ok()?;
    (0.0..60.0)
        .contains(&seconds)
        .then_some(minutes as f64 * 60. + seconds)
}

pub(super) fn parse_lrc(value: &str) -> Vec<LyricLine> {
    let offset = value
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("[offset:")?
                .strip_suffix(']')?
                .parse::<f64>()
                .ok()
        })
        .filter(|n| n.is_finite())
        .last()
        .unwrap_or(0.)
        / 1000.;
    let mut lines = Vec::new();
    for line in value.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some((tag, tail)) = rest.strip_prefix('[').and_then(|tag| tag.split_once(']')) {
            let Some(seconds) = lrc_timestamp(tag) else {
                break;
            };
            times.push(seconds);
            rest = tail.trim_start();
        }
        for &at in &times {
            let shift = offset + at - times[0];
            let mut words = String::new();
            let mut timing: Vec<LyricWord> = Vec::new();
            let mut begin = None;
            let mut tail = rest;
            while let Some((prefix, tagged)) = tail.split_once('<') {
                words.push_str(prefix);
                let Some((tag, suffix)) = tagged.split_once('>') else {
                    tail = &tail[prefix.len()..];
                    break;
                };
                let Some(time) = lrc_timestamp(tag) else {
                    words.push_str(&tail[prefix.len()..tail.len() - suffix.len()]);
                    tail = suffix;
                    continue;
                };
                let time = (time + shift).max(0.);
                if let Some(word_start) = begin
                    && timing.last().is_none_or(|word| word.byte_end < words.len())
                    && !words.is_empty()
                {
                    timing.push(LyricWord {
                        begin: word_start,
                        end: Some(time.max(word_start)),
                        byte_end: words.len(),
                    });
                }
                begin = Some(time);
                tail = suffix;
            }
            words.push_str(tail);
            if let Some(begin) = begin
                && timing.last().is_none_or(|word| word.byte_end < words.len())
                && !words.is_empty()
            {
                timing.push(LyricWord {
                    begin,
                    end: None,
                    byte_end: words.len(),
                });
            }
            timing.sort_by(|a, b| a.begin.total_cmp(&b.begin));
            let end = timing.last().and_then(|word| word.end);
            lines.push(LyricLine {
                seconds: (at + offset).max(0.),
                words,
                timing,
                end,
                ..LyricLine::default()
            });
        }
    }
    lines.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    lines
}

pub(super) fn external_agent() -> ureq::Agent {
    // Keep external requests on the configured proxy; localhost API requests use Api separately.
    let saved = crate::config::preference("proxy");
    let proxy = saved.as_str().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
        .or_else(|| ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"].iter()
            .filter_map(|key| std::env::var(key).ok()).find(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "http://127.0.0.1:2080".into());
    // Let the proxy resolve provider domains as well as transport HTTPS.
    let proxy = proxy.strip_prefix("socks5://")
        .map_or_else(|| proxy.clone(), |address| format!("socks5h://{address}"));
    ureq::Agent::config_builder()
        .proxy(Some(ureq::Proxy::new(&proxy).unwrap_or_else(|_| {
            ureq::Proxy::new("http://127.0.0.1:2080").unwrap()
        })))
        .build()
        .into()
}

fn article_attempts(track: &Track) -> Vec<(&'static str, &str, &'static str)> {
    let mut attempts = Vec::new();
    for source in ["primary", "en"] {
        for (name, kind) in [
            (Some(track.title.as_str()), "song"),
            (track.album_title.as_deref(), "album"),
            (Some(track.artist.as_str()), "artist"),
        ] {
            if let Some(name) = name.filter(|s| !s.trim().is_empty()) {
                if source == "primary" {
                    attempts.push(("lastfm", name, kind));
                    attempts.push(("ru", name, kind));
                } else {
                    attempts.push(("en", name, kind));
                }
            }
        }
    }
    attempts
}

fn wiki_pages(agent: &ureq::Agent, language: &str, query: &str, search: bool) -> Vec<Value> {
    let endpoint = format!("https://{language}.wikipedia.org/w/api.php");
    let mut request = agent
        .get(&endpoint)
        .header("User-Agent", CLIENT)
        .query("action", "query")
        .query("format", "json")
        .query("prop", "extracts|info|pageprops|langlinks|pageimages")
        .query("piprop", "thumbnail")
        .query("pithumbsize", "640")
        .query("lllang", "ru")
        .query("lllimit", "1")
        .query("exintro", "1")
        .query("explaintext", "1")
        .query("exchars", "5000")
        .query("inprop", "url")
        .query("redirects", "1")
        .query("utf8", "1");
    request = if search {
        request
            .query("generator", "search")
            .query("gsrsearch", query)
            .query("gsrlimit", "5")
            .query("gsrnamespace", "0")
    } else {
        request.query("titles", query)
    };
    let Ok(mut response) = request
        .config()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
    else {
        return Vec::new();
    };
    let Ok(value) = response.body_mut().read_json::<Value>() else {
        return Vec::new();
    };
    let mut pages: Vec<Value> = value["query"]["pages"]
        .as_object()
        .map(|pages| pages.values().cloned().collect())
        .unwrap_or_default();
    pages.sort_by_key(|p| p["index"].as_u64().unwrap_or(u64::MAX));
    pages
}

fn russian_link(page: &Value) -> Option<&str> {
    page["langlinks"]
        .as_array()?
        .iter()
        .find(|link| link["lang"].as_str() == Some("ru"))?["*"]
        .as_str()
}

fn article_label(kind: &str) -> &'static str {
    match kind {
        "song" => "О песне",
        "album" => "Об альбоме",
        _ => "Об исполнителе",
    }
}

fn article_result(
    page: &Value,
    language: &str,
    name: &str,
    artist: &str,
    kind: &str,
    verified_translation: bool,
) -> Option<(String, Option<(String, String)>)> {
    let (title, extract, url) = (
        page["title"].as_str()?,
        page["extract"].as_str()?,
        page["fullurl"].as_str()?,
    );
    if extract.trim().is_empty()
        || page["pageprops"].get("disambiguation").is_some()
        || !url.starts_with(&format!("https://{language}.wikipedia.org/"))
    {
        return None;
    }
    // A langlink from an exact, artist-verified article establishes translated identity.
    // Still validate the translated article's type; never use arbitrary search snippets.
    if !(if verified_translation {
        article_kind_matches(extract, kind)
    } else {
        article_matches(title, extract, name, artist, kind)
    }) {
        return None;
    }
    let label = article_label(kind);
    let fallback = if language == "en" {
        "Статья на английском (EN): подходящая русская статья не найдена.\n\n"
    } else {
        ""
    };
    Some((
        format!("{fallback}{label}: {title}\n\n{extract}"),
        Some((
            format!("{title} · {}", language.to_uppercase()),
            url.to_string(),
        )),
    ))
}

fn wiki_thumbnail(page: &Value) -> Option<String> {
    page["thumbnail"]["source"].as_str()
        .filter(|url| url.starts_with("https://upload.wikimedia.org/"))
        .map(str::to_owned)
}

pub(super) struct ArtistPreview {
    pub summary: String,
    pub image: Option<String>,
    pub listeners: Option<u64>,
}

pub(super) fn saved_artist_preview(api: &Api, track: &Track) -> Option<ArtistPreview> {
    let store = super::metadata_disk::Store::new(api)?;
    let info: Info = store.read(&super::metadata_disk::artist_info_key(track))?;
    let wiki = info.source.as_ref().is_some_and(|(_, url)| url.contains(".wikipedia.org/"));
    let summary = artist_summary(&info);
    Some(ArtistPreview {
        summary: if wiki { trim_wiki_lead(summary) } else { summary.into() },
        image: info.image,
        listeners: info.stats.as_ref().and_then(|stats| stats.listeners),
    })
}

fn artist_summary(info: &Info) -> &str {
    info.text.split("\n\n").find(|part| {
        !part.starts_with("Статья на английском") && !part.starts_with("Об исполнителе:")
    }).unwrap_or("").trim()
}

pub(super) fn artist_preview(api: &Api, track: &Track, needs_image: bool) -> Option<ArtistPreview> {
    let artist = Track { artist: track.artist.clone(), artist_ref: track.artist_ref.clone(), ..Track::default() };
    let agent = external_agent();
    let key = lastfm::key().filter(|_| !crate::config::test());
    let info = fetch_artist_info(&agent, &artist, key.as_deref(), Some(api), |_| {}).ok();
    let wiki = info.as_ref().and_then(|info| info.source.as_ref())
        .is_some_and(|(_, url)| url.contains(".wikipedia.org/"));
    let summary = info.as_ref().map_or("", artist_summary);
    let image = info.as_ref().and_then(|info| info.image.clone()).or_else(|| {
        if !needs_image || crate::config::test() {
            return None;
        }
        let name = &artist.artist;
        ["ru", "en"].into_iter().find_map(|language| {
            wiki_pages(&agent, language, name, false).iter().find_map(|page| {
                article_result(page, language, name, name, "artist", false)?;
                wiki_thumbnail(page)
            })
        })
    });
    if info.is_none() && image.is_none() {
        return None;
    }
    Some(ArtistPreview {
        summary: if wiki { trim_wiki_lead(summary) } else { summary.into() },
        image,
        listeners: info.as_ref().and_then(|info| info.stats.as_ref()).and_then(|stats| stats.listeners),
    })
}

fn trim_wiki_lead(text: &str) -> String {
    // Wikipedia openings often append a birth date or an alternate spelling to
    // the subject's name. Keep parentheses in the biography itself.
    let mut lead = text;
    let mut name = None;
    let mut body = None;
    while let Some(open) = lead.find('(') {
        if open > 110 || lead[..open].contains(['.', '\n', '—']) {
            break;
        }
        let mut depth = 1u32;
        let close = lead[open + 1..].char_indices().find_map(|(i, ch)| {
            if ch == '(' { depth += 1; }
            if ch == ')' { depth -= 1; }
            (depth == 0).then_some(open + i + 1)
        });
        let Some(close) = close.filter(|close| *close - open < 210) else { break };
        let trailing = lead[close + 1..].trim_start();
        let explanation = &lead[open + 1..close];
        if !trailing.starts_with(['—', '–', '(', ',']) && !explanation.contains(['.', '́']) {
            break;
        }
        if name.is_none() {
            name = Some(lead[..open].trim_end());
        }
        body = Some(trailing);
        lead = trailing;
        if !lead.starts_with('(') { break; }
    }
    match (name, body) {
        (Some(name), Some(body)) if !body.is_empty() => format!("{name} {body}"),
        _ => text.into(),
    }
}

fn fetch_info(agent: &ureq::Agent, track: &Track) -> Result<Info, String> {
    let key = lastfm::key().filter(|_| !crate::config::test());
    if artist_only(track) {
        return fetch_artist_info(agent, track, key.as_deref(), None, |_| {});
    }
    let recording = lastfm_recording(agent, key.as_deref(), track);
    fetch_info_with_recording(agent, track, key.as_deref(), recording, saved_info(track))
}

fn artist_only(track: &Track) -> bool {
    track.title.trim().is_empty()
        && track.album_title.as_deref().is_none_or(|title| title.trim().is_empty())
}

struct CachedBiography {
    artist: String,
    allow_english: bool,
    received_at: Instant,
    info: Info,
}

static ARTIST_BIOGRAPHIES: Mutex<VecDeque<CachedBiography>> = Mutex::new(VecDeque::new());

fn fetch_artist_info(
    agent: &ureq::Agent,
    track: &Track,
    key: Option<&str>,
    api: Option<&Api>,
    report: impl FnOnce(lastfm::Failure),
) -> Result<Info, String> {
    if crate::config::test() || track.artist.trim().is_empty() {
        return fetch_info_with_recording(agent, track, None, None, None);
    }
    let artist = format!("{}:{}", track.artist_ref.as_deref().unwrap_or(""), track.artist.trim().to_lowercase());
    let allow_english = crate::config::preference("wiki_english").as_bool().unwrap_or(true);
    let cached = ARTIST_BIOGRAPHIES.lock().unwrap().iter().find(|entry| {
        entry.artist == artist && entry.allow_english == allow_english
    }).map(|entry| (entry.received_at.elapsed(), entry.info.clone()));

    // Keep verified text for an outage, while refreshing a healthy Last.fm cache periodically.
    if let Some((age, info)) = cached.as_ref()
        && *age < Duration::from_secs(3600)
        && info.source.as_ref().is_some_and(|(_, url)| lastfm::public_url(url).is_some())
    {
        return Ok(info.clone());
    }
    let mut lastfm = key.ok_or(lastfm::Failure::MissingKey).and_then(|key| {
        lastfm::lookup_checked(agent, key, "artist", &track.artist, &track.artist, "ru")
    });
    if let Some(api) = api
        && !lastfm.as_ref().is_ok_and(|entry| entry.summary.as_deref()
            .is_some_and(|summary| allow_english || russian_summary(summary)))
    {
        match lastfm::public_artist(api, track) {
            Ok(mut page) => {
                if let Ok(entry) = lastfm {
                    page.stats = entry.stats.or(page.stats);
                    if !entry.tags.is_empty() { page.tags = entry.tags; }
                }
                lastfm = Ok(page);
            }
            Err(reason) if matches!(lastfm, Err(lastfm::Failure::MissingKey)) => lastfm = Err(reason),
            Err(_) => {}
        }
    }
    let failure = match &lastfm {
        Ok(entry) => {
            if let Some(summary) = entry.summary.as_deref().filter(|summary| {
                allow_english || russian_summary(summary)
            }) {
                let info = Info {
                    text: format!("{}: {}\n\n{summary}", article_label("artist"), entry.title),
                    source: Some((entry.title.clone(), entry.url.clone())),
                    stats: entry.stats.clone(),
                    image: None,
                    tags: entry.tags.clone(),
                    published: entry.published.clone(),
                };
                cache_artist_biography(artist, allow_english, &info);
                return Ok(info);
            }
            lastfm::Failure::NoBiography
        }
        Err(failure) => *failure,
    };
    report(failure);
    let mut info = if let Some((_, info)) = cached {
        info
    } else {
        let unavailable = "Подходящая биография исполнителя в Википедии не найдена.";
        match fetch_info_with_recording(agent, track, None, None, None) {
            Ok(info) => {
                cache_artist_biography(artist, allow_english, &info);
                info
            }
            Err(_) if lastfm.as_ref().is_ok_and(|entry| {
                entry.stats.is_some() || !entry.tags.is_empty() || entry.published.is_some()
            }) => Info {
                text: unavailable.into(), source: None, stats: None,
                image: None, tags: Vec::new(), published: None,
            },
            Err(_) => return Err(unavailable.into()),
        }
    };
    if let Ok(entry) = lastfm {
        info.stats = entry.stats.or(info.stats);
        if !entry.tags.is_empty() {
            info.tags = entry.tags;
        }
        info.published = entry.published.or(info.published);
    }
    Ok(info)
}

fn cache_artist_biography(artist: String, allow_english: bool, info: &Info) {
    let mut cache = ARTIST_BIOGRAPHIES.lock().unwrap();
    cache.retain(|entry| entry.artist != artist || entry.allow_english != allow_english);
    if cache.len() >= 128 {
        cache.pop_front();
    }
    cache.push_back(CachedBiography {
        artist,
        allow_english,
        received_at: Instant::now(),
        info: info.clone(),
    });
}

fn saved_info(track: &Track) -> Option<Info> {
    let mut info = std::fs::read(companion_directory(track).join("info.json")).ok()
        .and_then(|bytes| serde_json::from_slice::<Info>(&bytes).ok())
        .filter(|info| !info.text.trim().is_empty())?;
    // Older companions sometimes stored fallback album or artist statistics for a track.
    if !track.title.trim().is_empty() && !info.stats.as_ref().is_some_and(|stats| {
        same(&stats.title, &track.title)
            && lastfm::public_url(&stats.url).is_some_and(|url| url.contains("/_/"))
    }) {
        info.stats = None;
        info.tags.clear();
        info.published = None;
    }
    Some(info)
}

fn lastfm_recording(agent: &ureq::Agent, key: Option<&str>, track: &Track) -> Option<lastfm::Entry> {
    if track.title.trim().is_empty() || track.artist.trim().is_empty() {
        return None;
    }
    lastfm::lookup(agent, key?, "song", &track.title, &track.artist, "ru")
}

fn russian_summary(text: &str) -> bool {
    let (letters, cyrillic) = text.chars().filter(|ch| ch.is_alphabetic())
        .fold((0, 0), |(letters, cyrillic), ch| {
            (letters + 1, cyrillic + usize::from(matches!(ch, 'А'..='я' | 'Ё' | 'ё')))
        });
    cyrillic >= 4 && cyrillic * 3 >= letters
}

fn fetch_info_with_recording(agent: &ureq::Agent, track: &Track, key: Option<&str>,
                             mut recording: Option<lastfm::Entry>, saved: Option<Info>) -> Result<Info, String> {
    if crate::config::test() {
        return saved.ok_or_else(|| "Articles unavailable in isolated fixture tests".into());
    }
    if track.artist.trim().is_empty() {
        return saved.ok_or_else(|| "Для поиска статьи нужен исполнитель.".into());
    }
    let is_recording = !track.title.trim().is_empty();
    let allow_cached_stats = recording.is_none();
    let mut stats = recording.as_ref().and_then(|entry| entry.stats.clone());
    let mut tags = recording.as_ref().map_or_else(Vec::new, |entry| entry.tags.clone());
    let mut published = recording.as_ref().and_then(|entry| entry.published.clone());
    if is_recording && allow_cached_stats && let Some(info) = &saved {
        stats = info.stats.clone();
        tags.clone_from(&info.tags);
        published.clone_from(&info.published);
    }
    // Cache English search results used to resolve translated Russian titles. They can
    // only be displayed after all three Russian stages have been exhausted.
    let mut english = std::collections::HashMap::new();
    let allow_english = crate::config::preference("wiki_english").as_bool().unwrap_or(true);
    let attempts = article_attempts(track);
    let (mut saved_ru, saved) = saved.map_or((None, None), |info| {
        if russian_summary(&info.text) { (Some(info), None) } else { (None, Some(info)) }
    });
    let mut deferred_lastfm = Vec::new();
    for &(language, name, kind) in &attempts {
        if language == "en" && let Some(mut cached) = saved_ru.take() {
            cached.stats = stats;
            cached.tags = tags;
            cached.published = published;
            return Ok(cached);
        }
        if language == "lastfm" {
            let entry = if kind == "song" {
                recording.take()
            } else {
                key.and_then(|key| lastfm::lookup(agent, key, kind, name, &track.artist, "ru"))
            };
            if let Some(entry) = entry {
                if !is_recording {
                    stats = stats.or(entry.stats);
                    if tags.is_empty() {
                        tags = entry.tags;
                    }
                    published = published.or(entry.published);
                }
                if let Some(summary) = entry.summary {
                    if !russian_summary(&summary) {
                        deferred_lastfm.push((kind, entry.title, entry.url, summary));
                        continue;
                    }
                    let label = article_label(kind);
                    return Ok(Info {
                        text: format!("{label}: {}\n\n{summary}", entry.title),
                        source: Some((entry.title, entry.url)),
                        stats,
                        image: None,
                        tags,
                        published,
                    });
                }
            }
            continue;
        }
        if language == "en" && !allow_english {
            continue;
        }
        let query = if kind == "artist" {
            format!("\"{}\"", name.replace('"', ""))
        } else {
            format!(
                "\"{}\" \"{}\" {}",
                name.replace('"', ""),
                track.artist.replace('"', ""),
                match (language, kind) {
                    ("ru", "song") => "песня",
                    ("ru", "album") => "альбом",
                    _ => kind,
                }
            )
        };
        let pages = if language == "en" {
            english
                .remove(&kind)
                .unwrap_or_else(|| wiki_pages(agent, language, &query, true))
        } else {
            wiki_pages(agent, language, &query, true)
        };
        for page in &pages {
            if let Some((text, source)) = article_result(page, language, name, &track.artist, kind, false) {
                return Ok(Info { text, source, stats, image: wiki_thumbnail(page), tags, published });
            }
        }
        if language == "ru" {
            let query = if kind == "artist" {
                format!("\"{}\"", name.replace('"', ""))
            } else {
                format!(
                    "\"{}\" \"{}\" {kind}",
                    name.replace('"', ""),
                    track.artist.replace('"', "")
                )
            };
            let pages = wiki_pages(agent, "en", &query, true);
            for page in &pages {
                if article_result(page, "en", name, &track.artist, kind, false).is_none() {
                    continue;
                }
                if let Some(translated_title) = russian_link(page) {
                    for translated in wiki_pages(agent, "ru", translated_title, false) {
                        if let Some((text, source)) =
                            article_result(&translated, "ru", name, &track.artist, kind, true)
                        {
                            return Ok(Info { text, source, stats, image: wiki_thumbnail(&translated).or_else(|| wiki_thumbnail(page)), tags, published });
                        }
                    }
                }
            }
            english.insert(kind, pages);
        }
    }
    if allow_english && let Some(key) = key {
        for &(language, name, kind) in &attempts {
            if language != "lastfm" {
                continue;
            }
            let candidate = deferred_lastfm.iter().find(|candidate| candidate.0 == kind).cloned()
                .or_else(|| {
                    let entry = lastfm::lookup(agent, key, kind, name, &track.artist, "en")?;
                    Some((kind, entry.title, entry.url, entry.summary?))
                });
            if let Some((kind, title, url, summary)) = candidate {
                let label = article_label(kind);
                return Ok(Info {
                    text: format!("{label}: {title}\n\n{summary}"),
                    source: Some((title, url)),
                    stats,
                    image: None,
                    tags,
                    published,
                });
            }
        }
    }
    if let Some(mut saved) = saved_ru.or(saved.filter(|_| allow_english)) {
        saved.stats = if allow_cached_stats { stats.or(saved.stats) } else { stats };
        if !tags.is_empty() || !allow_cached_stats {
            saved.tags = tags;
        }
        saved.published = if allow_cached_stats { published.or(saved.published) } else { published };
        return Ok(saved);
    }
    let unavailable = "Подходящая статья о песне, альбоме или исполнителе недоступна.";
    if stats.is_some() || !tags.is_empty() || published.is_some() {
        Ok(Info { text: unavailable.into(), source: None, stats, image: None, tags, published })
    } else {
        Err(unavailable.into())
    }
}

fn normalized(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().collect::<String>()
            } else {
                " ".into()
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn article_matches(title: &str, extract: &str, requested: &str, artist: &str, kind: &str) -> bool {
    let base = title.split(" (").next().unwrap_or(title);
    if !same(&normalized(base), &normalized(requested)) {
        return false;
    }
    let content = normalized(extract);
    let artist = normalized(artist);
    if artist.is_empty() || !format!(" {content} ").contains(&format!(" {artist} ")) {
        return false;
    }
    article_kind_matches(extract, kind)
}

fn article_kind_matches(extract: &str, kind: &str) -> bool {
    let intro = normalized(&extract.chars().take(700).collect::<String>());
    if kind == "song" {
        intro.split_whitespace().any(|w| {
            matches!(
                w,
                "song" | "single" | "песня" | "песни" | "сингл" | "композиция"
            )
        })
    } else if kind == "album" {
        intro
            .split_whitespace()
            .any(|w| matches!(w, "album" | "альбом" | "альбома"))
    } else if kind == "artist" {
        intro.split_whitespace().any(|w| {
            matches!(
                w,
                "singer"
                    | "songwriter"
                    | "musician"
                    | "rapper"
                    | "composer"
                    | "band"
                    | "duo"
                    | "певец"
                    | "певица"
                    | "музыкант"
                    | "рэпер"
                    | "композитор"
                    | "группа"
                    | "дуэт"
            )
        })
    } else {
        false
    }
}

pub(super) fn same(left: &str, right: &str) -> bool {
    left.trim().to_lowercase() == right.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_lyrics_stay_visible_for_late_results_of_the_same_request() {
        use LyricDocument::{Plain, Synced};
        assert!(LyricDocument::should_show(None, 1, Some(Synced)));
        assert!(!LyricDocument::should_show(Some((1, Synced)), 1, Some(Synced)));
        assert!(!LyricDocument::should_show(Some((1, Synced)), 1, None));
        assert!(LyricDocument::should_show(Some((1, Plain)), 1, Some(Synced)));
        assert!(LyricDocument::should_show(Some((1, Synced)), 2, Some(Synced)));
    }

    #[test]
    fn lrc_expands_multiple_timestamps_and_orders_lines() {
        let lines = parse_lrc("[ar:Someone]\n[00:20.50][00:05.125]Repeated\n[00:12]Middle");
        assert_eq!(
            lines,
            vec![
                LyricLine {
                    seconds: 5.125,
                    words: "Repeated".into(),
                    ..LyricLine::default()
                },
                LyricLine {
                    seconds: 12.0,
                    words: "Middle".into(),
                    ..LyricLine::default()
                },
                LyricLine {
                    seconds: 20.5,
                    words: "Repeated".into(),
                    ..LyricLine::default()
                },
            ]
        );
    }

    #[test]
    fn lrc_applies_millisecond_offset_and_preserves_instrumental_breaks() {
        let lines = parse_lrc("[offset:-500]\n[00:01.00]Hello\n[00:03.00]");
        assert_eq!(lines[0].seconds, 0.5);
        assert_eq!(
            lines[1],
            LyricLine {
                seconds: 2.5,
                words: String::new(),
                ..LyricLine::default()
            }
        );
    }

    #[test]
    fn lyric_cleanup_removes_only_explicit_headers_and_credits() {
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            ..Track::default()
        };
        let lines = vec![
            LyricLine {
                words: "Song - Artist".into(),
                ..LyricLine::default()
            },
            LyricLine {
                words: "Lyrics by: Someone".into(),
                ..LyricLine::default()
            },
            LyricLine {
                words: "Song".into(),
                ..LyricLine::default()
            },
            LyricLine {
                words: "♪".into(),
                ..LyricLine::default()
            },
        ];
        let cleaned = sanitize_synced_metadata(lines, &track);
        assert_eq!(
            cleaned
                .iter()
                .map(|line| line.words.as_str())
                .collect::<Vec<_>>(),
            ["Song", "♪"]
        );
        assert_eq!(
            sanitize_plain_metadata("Song - Artist\nLyrics by: Someone\nSong", &track),
            "Song"
        );
        assert_eq!(sanitize_plain_metadata("Song\n♪", &track), "Song\n♪");
    }

    #[test]
    fn plain_or_invalid_lyrics_never_acquire_fake_timestamps() {
        assert!(parse_lrc("Plain words\n[00:99]Invalid\n[00:NaN]Invalid").is_empty());
    }

    #[test]
    fn smooth_lyric_reveal_completes_the_whole_final_word_at_the_deadline() {
        let line = LyricLine {
            seconds: 1.,
            words: "Go now!".into(),
            timing: vec![
                LyricWord {
                    begin: 1.,
                    end: Some(2.),
                    byte_end: 3,
                },
                LyricWord {
                    begin: 2.,
                    end: Some(2.1),
                    byte_end: 6,
                },
            ],
            end: Some(2.02),
            ..LyricLine::default()
        };
        let ends = line.glyph_ends();
        assert_eq!(line.progress(&ends, 2., Some(4.), true), (3, 0));
        assert_eq!(line.progress(&ends, 2.015, Some(4.), true), (6, 0));
        assert_eq!(line.progress(&ends, 2.02, Some(4.), true), (7, 0));
    }

    #[test]
    fn romanized_timing_uses_new_byte_offsets_only_for_matching_text() {
        let mut line = parse_lrc("[00:00]<00:00.00>Тест <00:00.40>два<00:01.20>").remove(0);
        let original = line.clone();
        let local = RomanizedLine { text: "Test dva".into(), ends: vec![5, 8], backing: None };
        assert_eq!(line.display_romanized(Some(&local), false).as_deref(), Some("Test dva"));
        assert_eq!(line, original);
        assert_eq!(line.display_romanized(Some(&local), true).as_deref(), Some("Тест два"));
        assert_eq!(line.timed_parts().unwrap(), ["Test ", "dva"]);
        assert_eq!(line.progress(&line.glyph_ends(), 0.4, None, true), (5, 0));
        assert_eq!(line.timing[1].end, original.timing[1].end);
        let mut other = original;
        other.romanized = Some("Different".into());
        other.display_romanized(Some(&local), true);
        assert_eq!(other.words, "Different");
        assert!(other.timing.is_empty());
        assert_eq!(other.timed_end(), Some(1.2));
    }

    #[test]
    #[ignore = "requires ICU uconv with Cyrillic-Latin"]
    fn icu_batch_maps_syllables_without_changing_the_original() {
        let mut lines = parse_lrc("[00:00]<00:00.00>Те<00:00.40>ст <00:00.80>два<00:01.20>\n[00:02]Три");
        let backing = parse_lrc("[00:00.12]<00:00.12>Те<00:00.60>ст<00:01.00>").remove(0);
        lines[0].backing = Some(Box::new(backing.clone()));
        let versions = romanize_synced(&lines, 1, true);
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].text, "Test dva");
        assert_eq!(versions[0].ends, [2, 5, 8]);
        let echo = versions[0].backing.as_deref().unwrap();
        assert_eq!(echo.text, "Test");
        assert_eq!(echo.ends, [2, 4]);
        let mut display = backing.clone();
        assert_eq!(display.display_romanized(Some(echo), true).as_deref(), Some("Тест"));
        assert_eq!(display.timed_parts().unwrap(), ["Te", "st"]);
        assert_eq!(display.timing[1].begin, 0.6);
        assert_eq!(lines[0].backing.as_deref(), Some(&backing));
        assert!(versions[1].backing.is_none());
        assert_eq!(versions[1].text, "Tri");
        assert!(versions[1].ends.is_empty());
        assert_eq!(lines[0].words, "Тест два");
        let subtitles = romanize_synced(&lines, 1, false);
        assert!(subtitles[0].ends.is_empty());
        assert!(subtitles[0].backing.as_deref().unwrap().ends.is_empty());
        assert_eq!(subtitles[0].text, versions[0].text);
    }

    #[test]
    fn romanization_rejects_invalid_utf8_splits() {
        let mut line = parse_lrc("[00:00]<00:00.00>Тест <00:00.40>два<00:01.20>").remove(0);
        line.timing[0].byte_end = 1;
        assert!(line.timed_parts().is_none());
    }

    #[test]
    fn unknown_final_word_end_follows_previous_word_duration() {
        let lines = parse_lrc("[00:00]<00:00.00>Stay <00:00.40>here\n[00:10]Next");
        let line = &lines[0];
        let ends = line.glyph_ends();
        assert_eq!(line.progress(&ends, 0.65, Some(10.), true), (7, 8));
        assert_eq!(line.progress(&ends, 1., Some(10.), true), (9, 0));
    }

    #[test]
    fn wikipedia_artist_preview_removes_lead_notes_and_keeps_body_parentheses() {
        assert_eq!(
            trim_wiki_lead("Radiohead (англ. Radiohead) — британская рок-группа (с 1985 года)."),
            "Radiohead — британская рок-группа (с 1985 года)."
        );
        assert_eq!(
            trim_wiki_lead("Кино́ (первое название — «Гарин и гиперболоиды») — советская рок-группа."),
            "Кино́ — советская рок-группа."
        );
        assert_eq!(trim_wiki_lead("Radiohead — группа (Великобритания)."),
            "Radiohead — группа (Великобритания).");
    }

    #[test]
    fn wikipedia_accepts_specific_song_and_album_articles() {
        assert!(article_matches(
            "Hello (Adele song)",
            "Hello is a song by Adele.",
            "Hello",
            "Adele",
            "song"
        ));
        assert!(article_matches(
            "25 (Adele album)",
            "25 is a studio album by Adele.",
            "25",
            "Adele",
            "album"
        ));
    }

    #[test]
    fn wikipedia_rejects_artist_wrong_song_and_wrong_artist() {
        assert!(!article_matches(
            "Adele",
            "Adele released the song Hello.",
            "Hello",
            "Adele",
            "song"
        ));
        assert!(!article_matches(
            "Hello",
            "Hello is a song by Lionel Richie.",
            "Hello",
            "Adele",
            "song"
        ));
        assert!(!article_matches(
            "Hello",
            "Hello is a company founded by Adele.",
            "Hello",
            "Adele",
            "song"
        ));
    }

    #[test]
    fn russian_lastfm_prose_can_include_an_english_track_title() {
        assert!(russian_summary("Creep — дебютный сингл британской группы Radiohead."));
        assert!(!russian_summary("Zemfira (Земфира) is a singer and songwriter."));
    }

    #[test]
    fn descriptions_try_lastfm_and_russian_by_scope_before_english() {
        let track = Track {
            title: "Hello".into(),
            artist: "Adele".into(),
            album_title: Some("25".into()),
            ..Track::default()
        };
        assert_eq!(
            article_attempts(&track),
            vec![
                ("lastfm", "Hello", "song"),
                ("ru", "Hello", "song"),
                ("lastfm", "25", "album"),
                ("ru", "25", "album"),
                ("lastfm", "Adele", "artist"),
                ("ru", "Adele", "artist"),
                ("en", "Hello", "song"),
                ("en", "25", "album"),
                ("en", "Adele", "artist")
            ]
        );
        let artist = Track {
            artist: "Adele".into(),
            ..Track::default()
        };
        assert_eq!(
            article_attempts(&artist),
            vec![
                ("lastfm", "Adele", "artist"),
                ("ru", "Adele", "artist"),
                ("en", "Adele", "artist"),
            ]
        );
    }

    #[test]
    fn wikipedia_artist_stage_requires_exact_artist_and_biography() {
        assert!(article_matches(
            "Adele",
            "Adele is an English singer and songwriter.",
            "Adele",
            "Adele",
            "artist"
        ));
        assert!(!article_matches(
            "Adele",
            "Adele released the song Hello.",
            "Hello",
            "Adele",
            "song"
        ));
        assert!(!article_matches(
            "Adele",
            "Adele is a town.",
            "Adele",
            "Adele",
            "artist"
        ));
        assert!(!article_matches(
            "Madonna",
            "Madonna is a singer.",
            "Adele",
            "Adele",
            "artist"
        ));
    }

    #[test]
    fn wikipedia_translated_title_requires_verified_russian_langlink() {
        let english = serde_json::json!({"title":"The Wall", "extract":"The Wall is an album by Pink Floyd.",
            "fullurl":"https://en.wikipedia.org/wiki/The_Wall", "langlinks":[{"lang":"ru", "*":"Стена (альбом)"}]});
        assert!(article_result(&english, "en", "The Wall", "Pink Floyd", "album", false).is_some());
        assert_eq!(russian_link(&english), Some("Стена (альбом)"));
        let russian = serde_json::json!({"title":"Стена (альбом)", "extract":"Стена — студийный альбом группы Пинк Флойд.",
            "fullurl":"https://ru.wikipedia.org/wiki/Стена"});
        assert!(article_result(&russian, "ru", "The Wall", "Pink Floyd", "album", false).is_none());
        assert!(article_result(&russian, "ru", "The Wall", "Pink Floyd", "album", true).is_some());
        let wrong = serde_json::json!({"title":"Стена", "extract":"Стена — вертикальная конструкция.",
            "fullurl":"https://ru.wikipedia.org/wiki/Стена"});
        assert!(article_result(&wrong, "ru", "The Wall", "Pink Floyd", "album", true).is_none());
    }

    #[test]
    fn wikipedia_marks_english_fallback_and_validates_source_host() {
        let page = serde_json::json!({"title":"Hello (Adele song)", "extract":"Hello is a song by Adele.",
            "fullurl":"https://en.wikipedia.org/wiki/Hello"});
        let (content, link) = article_result(&page, "en", "Hello", "Adele", "song", false).unwrap();
        assert!(content.contains("английском (EN)"));
        assert!(link.unwrap().0.ends_with("· EN"));
        assert!(article_result(&page, "ru", "Hello", "Adele", "song", false).is_none());
    }

    #[test]
    fn track_metadata_uses_catalog_release_and_album_without_exposing_isrc() {
        let track = Track {
            reference: "dz:7".into(),
            title: "Hello".into(),
            artist: "Adele".into(),
            duration_s: Some(211.0),
            ..Track::default()
        };
        let catalog = serde_json::json!({"ref": "dz:7", "album_title": "25",
            "release_date": "2015-11-20", "duration_s": 212, "isrc": "EXAMPLE"});
        assert_eq!(catalog_track_facts(&track, &catalog).unwrap().text(),
            "Дата релиза: 2015-11-20\nАльбом: 25\nДлительность: 3:31");
        assert!(catalog_track_facts(&track, &serde_json::json!({"ref": "dz:8"})).is_none());
    }
}

/// Optional companion files for an explicitly requested permanent track download.
pub(super) fn warm_lyrics(store: &super::metadata_disk::Store, track: &Track) -> bool {
    let key = super::metadata_disk::track_key(track, "lyrics");
    let available = store.read::<super::lyric_sources::Match>(&key).is_some();
    match fetch_lyrics(&external_agent(), track) {
        Ok(found) if matches!(found.lyrics, Lyrics::Synced(_) | Lyrics::Plain(_)) => store.write(&key, &found),
        _ => available,
    }
}

pub(super) fn warm_info(store: &super::metadata_disk::Store, track: &Track) -> bool {
    let key = super::metadata_disk::track_key(track, "info");
    let available = store.read::<Info>(&key).is_some();
    match fetch_info(&external_agent(), track) {
        Ok(info) if !info.text.trim().is_empty() => store.write(&key, &info),
        _ => available,
    }
}

pub(super) fn warm_artist(store: &super::metadata_disk::Store, api: &Api, track: &Track) -> (bool, bool) {
    let key = super::metadata_disk::artist_info_key(track);
    let artist = Track { artist: track.artist.clone(), artist_ref: track.artist_ref.clone(), ..Track::default() };
    let agent = external_agent();
    let lastfm = lastfm::key().filter(|_| !crate::config::test());
    let info = fetch_artist_info(&agent, &artist, lastfm.as_deref(), Some(api), |_| ())
        .ok().filter(|info| !info.text.trim().is_empty() && store.write(&key, info))
        .or_else(|| store.read::<Info>(&key));
    let mut keys = std::collections::HashSet::new();
    let image = info.as_ref().and_then(|info| info.image.as_deref())
        .is_some_and(|url| store.record_art(api, url, &mut keys));
    (store.links(&key, &keys) && info.is_some(), image)
}

pub(super) fn save_extras(
    api: &Api,
    track: &Track,
    artwork: bool,
    lyrics: bool,
    info: bool,
) -> Result<(), String> {
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    let directory = companion_directory(track);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(&directory).map_err(|e| e.to_string())?;
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    fs::write(
        directory.join("track.json"),
        serde_json::to_vec_pretty(track).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let agent = external_agent();
    let mut errors = vec![];
    if artwork && !track.cover().is_empty() {
        match api.image(&track.cover()) {
            Ok(bytes) => {
                fs::write(directory.join("cover.img"), bytes).map_err(|e| e.to_string())?;
            }
            Err(e) => errors.push(e),
        }
    }
    if lyrics {
        match fetch_lyrics(&agent, track).map(|found| found.lyrics) {
            Ok(Lyrics::Plain(text)) => {
                fs::write(directory.join("lyrics.txt"), text).map_err(|e| e.to_string())?
            }
            Ok(Lyrics::Synced(lines)) => {
                if lines
                    .iter()
                    .any(|line| !line.timing.is_empty() || line.alternate || line.end.is_some()
                        || line.backing.is_some() || line.romanized.is_some() || line.translated.is_some())
                {
                    fs::write(
                        directory.join("lyrics.json"),
                        serde_json::to_vec(&lines).map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?;
                }
                let lrc = lines
                    .iter()
                    .map(|l| {
                        format!(
                            "[{:02}:{:05.2}]{}",
                            (l.seconds / 60.) as u64,
                            l.seconds % 60.,
                            l.words
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                fs::write(directory.join("lyrics.lrc"), lrc).map_err(|e| e.to_string())?;
            }
            Ok(Lyrics::Notice(e)) | Err(e) => errors.push(e),
        }
    }
    if info {
        match fetch_info(&agent, track) {
            Ok(info) => fs::write(
                directory.join("info.json"),
                serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?,
            Err(e) => errors.push(e),
        }
    }
    for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
        crate::config::record_change(
            "CREATE/MODIFY",
            &entry.path(),
            "explicit track download companion data",
        );
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Трек заказан; часть дополнительных данных недоступна: {}",
            errors.join(" · ")
        ))
    }
}

fn companion_directory(track: &Track) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    track.reference.hash(&mut hash);
    let root = if crate::config::test() {
        crate::config::test_root().join("downloads")
    } else {
        crate::config::root().join("native/downloads")
    };
    root.join(format!("{:016x}", hash.finish()))
}

#[cfg(test)]
mod live_proxy_checks {
    use super::*;

    #[test]
    #[ignore = "requires the authorized local proxy and configured Last.fm key"]
    fn live_lastfm_track_statistics_via_configured_proxy() {
        let track = Track {
            title: "Believe".into(),
            artist: "Cher".into(),
            ..Track::default()
        };
        let key = lastfm::key().expect("configured Last.fm API key");
        let entry = lastfm_recording(&external_agent(), Some(&key), &track)
            .expect("Last.fm returned metadata for Cher's Believe");
        let stats = entry.stats.expect("Last.fm track counters");
        assert!(stats.plays.is_some_and(|count| count > 0));
        assert!(stats.listeners.is_some_and(|count| count > 0));
        assert!(!entry.tags.is_empty());
    }

    #[test]
    #[ignore = "requires the authorized local proxy and configured Last.fm key"]
    fn live_lastfm_requests_russian_summary_for_track_album_and_artist() {
        let key = lastfm::key().expect("configured Last.fm API key");
        let agent = external_agent();
        for (kind, name) in [("song", "Creep"), ("album", "OK Computer"), ("artist", "Radiohead")] {
            let entry = lastfm::lookup(&agent, &key, kind, name, "Radiohead", "ru")
                .expect("Last.fm returned the requested entity");
            assert!(entry.summary.as_deref().is_some_and(russian_summary), "{kind}");
        }
    }

    #[test]
    #[ignore = "requires the authorized local proxy and LRCLIB"]
    fn live_lyrics_via_configured_socks_proxy() {
        let track = Track {
            title: "Creep".into(),
            artist: "Radiohead".into(),
            ..Track::default()
        };
        match fetch_lyrics(&external_agent(), &track)
            .expect("lyrics request via configured proxy")
            .lyrics
        {
            Lyrics::Synced(lines) => assert!(!lines.is_empty()),
            Lyrics::Plain(text) => assert!(!text.trim().is_empty()),
            Lyrics::Notice(_) => panic!("known reference song must return lyrics"),
        }
    }
}

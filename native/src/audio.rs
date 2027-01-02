//! In-process GStreamer audio pipeline. Remote providers are resolved by HomeMusic.
mod loudness;
use gstreamer::{self as gst, prelude::*};
use gtk::gio::prelude::FileExt;
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, Mutex, OnceLock},
};

pub struct Player {
    engine: RefCell<Pipeline>,
}

impl Player {
    pub fn new() -> Result<Self, String> {
        Ok(Self { engine: RefCell::new(Pipeline::new()?) })
    }

    // Seeking only requires preroll. Waiting for a full network buffer here
    // would fetch several more seconds that the seek immediately discards.
    pub fn prerolled(&self) -> bool {
        let engine = self.engine.borrow();
        engine.poll();
        !engine.idle.get() && !engine.preroll.get()
    }

    pub fn ready(&self) -> bool {
        self.prerolled() && !self.engine.borrow().buffering.get()
    }

    pub fn replace_prepared(&self, prepared: Self, paused: bool) {
        let prepared = prepared.engine.into_inner();
        let old = self.engine.replace(prepared);
        let volume = old.pipeline.property::<f64>("volume");
        let mute = old.pipeline.property::<bool>("mute");
        drop(old);
        let engine = self.engine.borrow();
        engine.pipeline.set_property("volume", volume);
        engine.pipeline.set_property("mute", mute);
        engine.set("pause", if paused { "yes" } else { "no" });
    }

    pub fn set(&self, key: &str, value: &str) {
        self.engine.borrow().set(key, value)
    }

    pub fn number(&self, key: &str) -> f64 {
        self.engine.borrow().number(key)
    }

    pub fn spectrum(&self, enabled: bool) -> [f64; 7] {
        self.engine.borrow().spectrum(enabled)
    }

    pub fn position(&self) -> Option<f64> {
        self.engine.borrow().position()
    }

    pub fn flag(&self, key: &str) -> bool {
        self.engine.borrow().flag(key)
    }

    pub fn take_end(&self) -> bool {
        self.engine.borrow().take_end()
    }

    pub fn take_failure(&self) -> bool {
        self.engine.borrow().take_failure()
    }

    pub fn loading(&self) -> bool {
        self.engine.borrow().loading()
    }

    pub fn load(&self, url: &str, cookie: &str, paused: bool, buffer: u64) -> bool {
        self.engine.borrow().load(url, cookie, paused, buffer)
    }

    pub fn load_local(&self, path: &std::path::Path, paused: bool, buffer: u64) -> bool {
        self.engine.borrow().load_local(path, paused, buffer)
    }

    pub fn command(&self, args: &[&str]) -> bool {
        self.engine.borrow().command(args)
    }

    pub fn toggle(&self) {
        self.engine.borrow().toggle()
    }
}

struct Pipeline {
    pipeline: gst::Element,
    bus: gst::Bus,
    cookie: Arc<Mutex<String>>,
    paused: Cell<bool>,
    idle: Cell<bool>,
    ended: Cell<bool>,
    failed: Cell<bool>,
    preroll: Cell<bool>,
    buffering: Cell<bool>,
    spectrum: RefCell<Option<gst::Element>>,
    normalized: Cell<bool>,
    band_levels: Cell<[f64; 7]>,
    analysis_enabled: Cell<bool>,
}
impl Pipeline {
    fn new() -> Result<Self, String> {
        static AUDIO_REGISTRY: OnceLock<Result<(), String>> = OnceLock::new();
        AUDIO_REGISTRY.get_or_init(|| {
            gst::init().map_err(|error| error.to_string())?;
            // Mixed audio/video streams can activate NVDEC during autoplugging even
            // when playbin only exposes audio. Do not rank CUDA video factories.
            for feature in gst::Registry::get().features_by_plugin("nvcodec") {
                feature.set_rank(gst::Rank::NONE);
            }
            Ok(())
        }).clone()?;
        let pipeline = gst::ElementFactory::make("playbin3")
            .build()
            .map_err(|e| e.to_string())?;
        // Audio-only, bounded network buffering; no video decoder or external player process.
        pipeline.set_property_from_str("flags", "audio+buffering");
        pipeline.set_property("buffer-duration", 8_000_000_000i64);
        pipeline.set_property("buffer-size", 2_097_152i32);
        pipeline.set_property("volume", 0.04f64);
        if crate::config::test() && std::env::var_os("HOMEMUSIC_TEST_AUDIO").is_none() {
            let sink = gst::ElementFactory::make("fakesink")
                .property("sync", true)
                .build()
                .map_err(|error| error.to_string())?;
            pipeline.set_property("audio-sink", sink);
        }
        let cookie = Arc::new(Mutex::new(String::new()));
        let header = cookie.clone();
        pipeline.connect("source-setup", false, move |values| {
            if let Ok(source) = values[1].get::<gst::Element>() {
                if source.find_property("cookies").is_some() {
                    let cookie = header.lock().unwrap().clone();
                    source.set_property("cookies", gst::glib::StrV::from(vec![cookie]));
                }
                if source.find_property("extra-headers").is_some() {
                    let c = header.lock().unwrap().clone();
                    source.set_property(
                        "extra-headers",
                        gst::Structure::builder("headers")
                            .field("Cookie", c)
                            .build(),
                    );
                }
                if source.find_property("proxy").is_some() {
                    source.set_property("proxy", "");
                }
            }
            None
        });
        let bus = pipeline.bus().ok_or("Нет шины GStreamer")?;
        Ok(Self {
            pipeline,
            bus,
            cookie,
            paused: Cell::new(false),
            idle: Cell::new(true),
            ended: Cell::new(false),
            failed: Cell::new(false),
            preroll: Cell::new(false),
            buffering: Cell::new(false),
            spectrum: RefCell::new(None),
            normalized: Cell::new(false),
            band_levels: Cell::new([0.; 7]),
            analysis_enabled: Cell::new(false),
        })
    }
    fn poll(&self) {
        for message in self.bus.iter() {
            match message.view() {
                gst::MessageView::Eos(..) => {
                    self.ended.set(true);
                    self.idle.set(true);
                }
                gst::MessageView::Buffering(progress) => {
                    self.buffering.set(progress.percent() < 100);
                }
                gst::MessageView::StateChanged(state)
                    if message.src().is_some_and(|source| {
                        source == self.pipeline.upcast_ref::<gst::Object>()
                    }) =>
                {
                    if state.current() == gst::State::Playing
                        || (self.paused.get() && state.current() == gst::State::Paused)
                    {
                        self.preroll.set(false);
                    }
                }
                gst::MessageView::Element(element) if self.analysis_enabled.get() => {
                    if let Some(structure) = element.structure()
                        && structure.name() == "spectrum"
                        && let Ok(levels) = structure.get::<gst::List>("magnitude")
                    {
                        let ranges = [0..1, 1..2, 2..4, 4..7, 7..13, 13..23, 23..46];
                        self.band_levels.set(ranges.map(|range| {
                            let magnitude = levels
                                .as_slice()
                                .get(range)
                                .unwrap_or(&[])
                                .iter()
                                .filter_map(|value| value.get::<f32>().ok())
                                .fold(-80.0_f32, f32::max);
                            ((f64::from(magnitude) + 62.) / 46.).clamp(0., 1.)
                        }));
                    }
                }
                gst::MessageView::Error(e) => {
                    eprintln!("Audio pipeline: {}", e.error());
                    self.idle.set(true);
                    self.failed.set(true);
                }
                _ => (),
            }
        }
    }
    fn set(&self, key: &str, value: &str) {
        match key {
            "volume" => self.pipeline.set_property(
                "volume",
                (value.parse::<f64>().unwrap_or(20.).clamp(0., 100.) / 100.).powi(2),
            ),
            "mute" => self.pipeline.set_property("mute", value == "yes"),
            "pause" => {
                let pause = value == "yes";
                self.paused.set(pause);
                let _ = self.pipeline.set_state(if pause {
                    gst::State::Paused
                } else {
                    gst::State::Playing
                });
            }
            _ => (),
        }
    }
    fn number(&self, key: &str) -> f64 {
        self.poll();
        match key {
            "time-pos" => self.position().unwrap_or(0.),
            "duration" => self
                .pipeline
                .query_duration::<gst::ClockTime>()
                .map(|v| v.nseconds() as f64 / 1e9)
                .unwrap_or(0.),
            "volume" => self.pipeline.property::<f64>("volume").sqrt() * 100.,
            _ => 0.,
        }
    }
    fn spectrum(&self, enabled: bool) -> [f64; 7] {
        if self.analysis_enabled.replace(enabled) != enabled {
            self.band_levels.set([0.; 7]);
            if let Some(spectrum) = self.spectrum.borrow().as_ref() {
                spectrum.set_property("post-messages", enabled);
            }
        }
        self.band_levels.get()
    }

    fn position(&self) -> Option<f64> {
        self.pipeline
            .query_position::<gst::ClockTime>()
            .map(|value| value.nseconds() as f64 / 1e9)
    }
    fn flag(&self, key: &str) -> bool {
        self.poll();
        match key {
            "pause" => self.paused.get(),
            "normalized" => self.normalized.get(),
            "mute" => self.pipeline.property::<bool>("mute"),
            "idle-active" => self.idle.get(),
            _ => false,
        }
    }
    fn take_end(&self) -> bool {
        self.poll();
        self.ended.replace(false)
    }
    fn take_failure(&self) -> bool {
        self.poll();
        self.failed.replace(false)
    }
    fn loading(&self) -> bool {
        self.poll();
        !self.idle.get() && !self.paused.get() && (self.preroll.get() || self.buffering.get())
    }
    fn load(&self, url: &str, cookie: &str, paused: bool, buffer: u64) -> bool {
        if !url.starts_with(&format!("{}/", crate::config::backend())) {
            return false;
        }
        self.load_uri(url, cookie, paused, buffer)
    }

    fn load_local(&self, path: &std::path::Path, paused: bool, buffer: u64) -> bool {
        if !path.is_file() {
            return false;
        }
        let uri = gtk::gio::File::for_path(path).uri();
        self.load_uri(&uri, "", paused, buffer)
    }

    fn configure_filter(&self) {
        let enabled = crate::config::preference("normalize_volume") == true;
        if !enabled && !self.normalized.get() && self.spectrum.borrow().is_some() {
            return;
        }
        // A new meter for every URI, including pre-rolled source replacements.
        if enabled {
            match loudness::filter() {
                Ok((bin, spectrum)) => {
                    self.pipeline.set_property("audio-filter", bin.upcast::<gst::Element>());
                    self.spectrum.replace(spectrum);
                    self.normalized.set(true);
                    self.analysis_enabled.set(false);
                    return;
                }
                Err(error) => eprintln!("Audio normalization unavailable: {error}"),
            }
        }
        let spectrum = gst::ElementFactory::make("spectrum")
            .property("bands", 128u32)
            .property("interval", 50_000_000u64)
            .property("threshold", -80i32)
            .property("post-messages", false)
            .build()
            .ok();
        self.pipeline.set_property("audio-filter", spectrum.as_ref());
        self.spectrum.replace(spectrum);
        self.normalized.set(false);
        self.analysis_enabled.set(false);
    }

    fn load_uri(&self, url: &str, cookie: &str, paused: bool, buffer: u64) -> bool {
        let _ = self.pipeline.set_state(gst::State::Null);
        self.poll();
        self.configure_filter();
        self.band_levels.set([0.; 7]);
        self.buffering.set(false);
        self.preroll.set(true);
        let (seconds, bytes) = match buffer {
            1 => (3_i64, 1_048_576_i32),
            2 => (16, 4_194_304),
            _ => (8, 2_097_152),
        };
        self.pipeline
            .set_property("buffer-duration", seconds * 1_000_000_000);
        self.pipeline.set_property("buffer-size", bytes);
        *self.cookie.lock().unwrap() = cookie.into();
        self.pipeline.set_property("uri", url);
        self.ended.set(false);
        self.paused.set(paused);
        self.failed.set(false);
        let loaded = self
            .pipeline
            .set_state(if paused {
                gst::State::Paused
            } else {
                gst::State::Playing
            })
            .is_ok();
        self.idle.set(!loaded);
        loaded
    }
    fn command(&self, args: &[&str]) -> bool {
        match args.first().copied() {
            Some("stop") => {
                let _ = self.pipeline.set_state(gst::State::Null);
                self.idle.set(true);
                self.ended.set(false);
                self.failed.set(false);
                true
            }
            Some("seek") => {
                let seconds = args
                    .get(1)
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.)
                    .max(0.);
                self.ended.set(false);
                self.pipeline
                    .seek_simple(
                        gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                        gst::ClockTime::from_nseconds((seconds * 1e9) as u64),
                    )
                    .is_ok()
            }
            Some("cycle") => {
                self.toggle();
                true
            }
            _ => false,
        }
    }
    fn toggle(&self) {
        self.set("pause", if self.paused.get() { "no" } else { "yes" });
    }
}
impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

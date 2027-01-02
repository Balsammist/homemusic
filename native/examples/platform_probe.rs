//! Test the native GTK and audio runtime without building the desktop client.
use gstreamer::{self as gst, prelude::*};
use gtk::{gio, glib, prelude::*};
use std::error::Error;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn wait_for(
    player: &gst::Element,
    state: gst::State,
    positions_ms: std::ops::RangeInclusive<u64>,
) -> Result<u64> {
    let bus = player.bus().ok_or("no playback bus")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(12) {
        glib::MainContext::default().iteration(false);
        while let Some(message) = bus.pop() {
            if let gst::MessageView::Error(error) = message.view() {
                return Err(error.error().into());
            }
        }
        if player.current_state() == state
            && let Some(position) = player.query_position::<gst::ClockTime>()
            && positions_ms.contains(&position.mseconds())
        {
            return Ok(position.mseconds());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!("timeout waiting for {state:?} at {positions_ms:?} ms").into())
}

fn playback(player: &gst::Element) -> Result<()> {
    player.set_state(gst::State::Playing)?;
    let start = wait_for(player, gst::State::Playing, 250..=4000)?;
    player.set_state(gst::State::Paused)?;
    let paused = wait_for(player, gst::State::Paused, start..=5000)?;
    player.seek_simple(
        gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
        gst::ClockTime::from_seconds(9),
    )?;
    let seek = wait_for(player, gst::State::Paused, 8900..=9100)?;
    player.set_state(gst::State::Playing)?;
    let resumed = wait_for(player, gst::State::Playing, 9400..=13000)?;
    println!("play={start} pause={paused} seek={seek} resume={resumed} ms");
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let file = gio::File::for_path(args.next().ok_or("expected local WAV path")?);
    let http = args.next().ok_or("expected HTTP fixture URL")?;
    let http = http.to_str().ok_or("invalid fixture URL")?;
    gtk::init()?;
    gst::init()?;
    println!(
        "GTK {}.{}.{} Pango {} {}",
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        pango::version_string(),
        gst::version_string(),
    );
    let label = gtk::Label::new(None);
    let window = gtk::Window::builder()
        .title("HomeMusic")
        .default_width(360)
        .default_height(160)
        .child(&label)
        .build();
    window.present();
    for (name, uri) in [
        ("Локальный WAV", file.uri().to_string()),
        ("HTTP", http.into()),
    ] {
        label.set_text(name);
        println!("{name}");
        let player = gst::ElementFactory::make("playbin3").build()?;
        player.set_property_from_str("flags", "audio+buffering");
        player.set_property("uri", uri);
        let result = playback(&player);
        player.set_state(gst::State::Null)?;
        result?;
        if !window.is_mapped() {
            return Err("GTK window was not mapped".into());
        }
    }
    window.close();
    Ok(())
}

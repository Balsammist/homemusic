//! Per-stream R128 measurement before playbin's user volume and mute.
use ebur128::{EbuR128, Mode};
use gstreamer::{self as gst, prelude::*};
use std::sync::Mutex;

const TARGET_LUFS: f64 = -16.;
const PEAK_LIMIT: f32 = 0.89; // about -1 dBFS
const MAX_BOOST_DB: f64 = 12.;

struct Leveler {
    meter: EbuR128,
    frames: usize,
    gain: f32,
    samples: Vec<f32>,
}

impl Leveler {
    fn new(channels: u32, rate: u32) -> Option<Self> {
        let meter =
            EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM).ok()?;
        Some(Self {
            meter,
            frames: 0,
            gain: 1.,
            samples: Vec::new(),
        })
    }

    fn process(&mut self, bytes: &mut [u8]) {
        let channels = self.meter.channels() as usize;
        if bytes.is_empty() || bytes.len() % (4 * channels) != 0 {
            return;
        }
        self.samples.clear();
        self.samples.extend(bytes.chunks_exact(4).map(|b| {
            let x = f32::from_le_bytes(b.try_into().unwrap());
            if x.is_finite() { x } else { 0. }
        }));
        if self.meter.add_frames_f32(&self.samples).is_err() {
            return;
        }
        let frames = self.samples.len() / channels;
        let rate = self.meter.rate() as f64;
        self.frames += frames;
        // The first integrated block needs 400 ms. Compensate the empty portion
        // of the momentary window, but never boost a partial block.
        let filled = self.frames as f64 / (0.4 * rate);
        let level = if filled < 1. {
            self.meter
                .loudness_momentary()
                .map(|l| l - 10. * filled.log10())
        } else {
            self.meter.loudness_global()
        };
        let desired = match level {
            Ok(l) if l.is_finite() && l > -60. => {
                let boost = if filled < 1. { 0. } else { MAX_BOOST_DB };
                10_f64.powf((TARGET_LUFS - l).min(boost) / 20.) as f32
            }
            _ => 1.,
        };
        // Link channels. Check actual samples as well as interpolated peaks
        // (the oversampler has a short delay). Limit before ramping up.
        let peak = self.samples.iter().fold(0.0_f32, |p, v| p.max(v.abs()));
        let peak = (0..channels as u32)
            .filter_map(|ch| self.meter.prev_true_peak(ch).ok())
            .fold(peak, |p, v| p.max(v as f32));
        let ceiling = PEAK_LIMIT / peak.max(1e-9);
        let start = self.gain.min(ceiling);
        let seconds = if desired < start { 0.035 } else { 0.5 };
        let blend = 1. - (-(frames as f64) / (rate * seconds)).exp() as f32;
        self.gain = if self.frames == frames {
            desired
        } else {
            start + (desired - start) * blend
        }
        .min(ceiling);
        for (i, (dest, sample)) in bytes.chunks_exact_mut(4).zip(&self.samples).enumerate() {
            let fraction = (i / channels + 1) as f32 / frames as f32;
            let gain = start + (self.gain - start) * fraction;
            dest.copy_from_slice(&(sample * gain).clamp(-PEAK_LIMIT, PEAK_LIMIT).to_le_bytes());
        }
    }
}

// Negotiate floating point only for the optional filter. Keep the original
// sample rate, including when switching between files and network streams.
pub(super) fn filter() -> Result<(gst::Bin, Option<gst::Element>), String> {
    let spectrum = if gst::ElementFactory::find("spectrum").is_some() {
        "spectrum name=visual bands=128 interval=50000000 threshold=-80 post-messages=false !"
    } else {
        ""
    };
    let bin = gst::parse::bin_from_description(&format!(
        "audioconvert ! audio/x-raw,format=F32LE,layout=interleaved,channels=(int)[1,2] ! identity name=meter ! {spectrum} audioconvert"
    ), true).map_err(|e| e.to_string())?;
    let pad = bin
        .by_name("meter")
        .and_then(|e| e.static_pad("src"))
        .ok_or("Missing meter pad")?;
    let leveler = Mutex::new(None::<Leveler>);
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        if let Some(buffer) = info.buffer_mut()
            && let Some(caps) = pad.current_caps()
            && let Some(s) = caps.structure(0)
            && let (Ok(rate), Ok(channels)) = (s.get::<i32>("rate"), s.get::<i32>("channels"))
            && let Ok(mut state) = leveler.lock()
        {
            if state.as_ref().is_none_or(|v| {
                v.meter.rate() != rate as u32 || v.meter.channels() != channels as u32
            }) {
                *state = Leveler::new(channels as u32, rate as u32);
            }
            if let Some(v) = state.as_mut()
                && let Ok(mut map) = buffer.make_mut().map_writable()
            {
                v.process(map.as_mut_slice());
            }
        }
        gst::PadProbeReturn::Ok
    })
    .ok_or("Missing meter probe")?;
    let visual = bin.by_name("visual");
    Ok((bin, visual))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_and_loud_sources_converge_and_leave_headroom() {
        for (rate, channels, amplitude) in [(44100, 2, 0.05_f32), (48000, 2, 0.95), (16000, 1, 0.3)]
        {
            let mut filter = Leveler::new(channels, rate).unwrap();
            let mut output = EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK).unwrap();
            let mut input = Vec::new();
            for i in 0..rate / 50 {
                let value =
                    amplitude * (std::f32::consts::TAU * 1000. * i as f32 / rate as f32).sin();
                for _ in 0..channels {
                    input.extend(value.to_le_bytes());
                }
            }
            for n in 0..250 {
                let mut block = input.clone();
                filter.process(&mut block);
                if n >= 150 {
                    let samples = block
                        .chunks_exact(4)
                        .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
                        .collect::<Vec<_>>();
                    output.add_frames_f32(&samples).unwrap();
                }
            }
            let level = output.loudness_global().unwrap();
            let peak = output.true_peak(0).unwrap();
            eprintln!(
                "{rate} Hz x {channels}, amplitude {amplitude}: {level:.2} LUFS, peak {peak:.3}"
            );
            assert!((level - TARGET_LUFS).abs() < 0.3);
            assert!(peak < 0.9);
            // A sudden full-scale transient after the quiet source must not clip.
            let mut transient = vec![1_f32.to_le_bytes(); 1024].concat();
            filter.process(&mut transient);
            assert!(
                transient
                    .chunks_exact(4)
                    .all(|s| f32::from_le_bytes(s.try_into().unwrap()).abs() <= PEAK_LIMIT)
            );
        }
    }

    #[test]
    fn silence_is_not_boosted() {
        let mut filter = Leveler::new(2, 48000).unwrap();
        let mut silence = vec![0; 48000 * 8];
        filter.process(&mut silence);
        assert_eq!(filter.gain, 1.);
        assert!(silence.iter().all(|&b| b == 0));
    }
}

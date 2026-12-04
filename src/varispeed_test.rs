//! `dirge-viz --varispeed-test [FILE]`: do the instruments show what the
//! speakers get at a held speed?
//!
//! For each speed, the deck plays the signal and the exact output is
//! recorded (audio::record_deck). Each instrument then runs two ways, stepped
//! at 60 frames per second as in the app: as the app runs it (the file,
//! measured at the heard rate: analysis::Audio::rate) and on the recording
//! (the truth: what reached the speakers, measured at the device rate). The
//! table is the largest disagreement over the last 2 s, in dB:
//!
//! - SPECTRUM: the chord's tone peaks; for music, 1/6-octave smoothed, per
//!   column within 40 dB of the loudest. (Its window spans a fixed number
//!   of file frames, so at speed s it covers 1/s the heard time: resolution
//!   scales with the speed, levels and frequencies don't. Smoothing and
//!   peaks compare what doesn't.)
//!   Below 150 Hz, reported apart: there the display interpolates between
//!   FFT bins, and app and truth have their bins at different heard
//!   frequencies (the same spectrum sampled on two grids).
//! - BARS: per third-octave band (fast), within 30 dB of the loudest.
//!   The worst is on a skirt: a band next to a tone, 15-25 dB down. The app
//!   runs its band filters at the heard rate, the truth at the device's;
//!   the same bands' skirts differ a little, more so the lower the heard
//!   rate (half speed: 22 kHz), so up to ~1.5 dB at the slowest speeds.
//!   Bands holding a tone stay within ~0.5 dB.
//! - M / S: momentary and short-term loudness.
//! - SCOPE: largest trace difference, dB below full scale.
//!
//! Signals: a chord of steady tones (40 Hz - 8 kHz), and FILE if given.

use std::sync::Arc;

use crate::analysis::{Heard, Mirrored, Spectrum};
use crate::audio::{Track, record_deck};
use crate::meters::Meters;
use crate::rta::{Resolution, Response, Rta};
use crate::scope::{Acquisition, Band, Lanes, Scope, ScopeParams};

const SECS: f64 = 6.0;
/// The pitch's range, reverse, and the platter's slow speeds (45 at 33 =
/// 20/27, half) with the pitch at its ends.
const SPEEDS: [f64; 13] = [
    0.92,
    0.96,
    1.04,
    1.08,
    -1.0,
    -1.08,
    20.0 / 27.0,
    20.0 / 27.0 * 0.92,
    20.0 / 27.0 * 1.08,
    0.5,
    0.5 * 0.92,
    0.5 * 1.08,
    -0.5,
];
/// Below this the display's columns are narrower than an FFT bin and it
/// interpolates between bins, whose heard frequencies scale with the speed:
/// app and truth sample the same spectrum on different grids. Reported
/// separately.
const SPECTRUM_LF: f64 = 150.0;
const TONES: [f64; 7] = [40.0, 100.0, 250.0, 630.0, 1600.0, 4000.0, 8000.0];

fn chord(sr: u32, secs: f64) -> Track {
    let n = (secs * sr as f64) as usize;
    let samples = (0..n)
        .flat_map(|i| {
            let v: f64 = TONES
                .iter()
                .map(|f| 0.08 * (std::f64::consts::TAU * f * i as f64 / sr as f64).sin())
                .sum();
            [v as f32, (v * 0.7) as f32]
        })
        .collect();
    Track { name: "tone chord".into(), sample_rate: sr, samples, info: Default::default() }
}

struct Worst {
    spectrum: f32,
    spectrum_lf: f32,
    bars: f32,
    m: f64,
    s: f64,
    scope: f32,
}

/// `tones`: the signal is the chord (compare its peaks); otherwise music.
fn compare(track: &Arc<Track>, speed: f64, from: f64, tones: bool) -> Worst {
    let sr = track.sample_rate as f64;
    // (Recorded a little past the end, so the last sweep has its samples.)
    let (rec, start) = record_deck(track.clone(), speed, from, SECS + 0.5);
    let rate = sr * speed.abs();
    // Off 1x the speakers' band ends where the playback filter does.
    let limit = if speed.abs() == 1.0 { f64::INFINITY } else { crate::resample::heard_limit(sr, sr, speed) };
    let heard = Heard { track, end: i64::MAX, rate, limit, before: None, after: None };
    let mut w = Worst { spectrum: 0.0, spectrum_lf: 0.0, bars: 0.0, m: 0.0, s: 0.0, scope: 0.0 };
    let (mut sp_a, mut sp_t) = (Spectrum::new(8192, 4, crate::render::SPEC_COLS), Spectrum::new(8192, 4, crate::render::SPEC_COLS));
    sp_a.tilt = 0.0;
    sp_t.tilt = 0.0;
    if !tones {
        sp_a.smoothing = 1.0 / 6.0;
        sp_t.smoothing = 1.0 / 6.0;
    }
    let cols = sp_a.current.len();
    let col = |f: f64| ((f / crate::analysis::F_MIN as f64).ln() / (crate::analysis::F_MAX / crate::analysis::F_MIN).ln() as f64 * cols as f64) as usize;
    let (mut rta_a, mut rta_t) = (Rta::new(), Rta::new());
    let (mut m_a, mut m_t) = (Meters::new(), Meters::new());
    let (mut sc_a, mut sc_t) = (Scope::default(), Scope::default());
    let params = ScopeParams {
        span: 0.02 * sr,
        points: 1024,
        trigger: crate::scope::Trigger::Free,
        lanes: Lanes::MidSide,
        band: Band::Full,
        crossover: crate::analysis::Crossover { low_hz: 246.0, high_hz: 2484.0 },
        acquisition: Acquisition::Sample,
        depth: 1,
    };
    let frames = (SECS * 60.0) as usize;
    // Scope: in reverse, the app mirrors about where the reverse began.
    let pivot = start.round() as i64;
    for f in 1..=frames {
        // Recording index j (device frames) is track position start + j * speed.
        let j = (f as f64 * sr / 60.0).floor();
        let pos = start + j * speed;
        let dt = 1.0 / 60.0;
        sp_a.update(&heard, pos, dt);
        sp_t.update(&rec, j, dt);
        rta_a.update(&heard, pos, dt, Resolution::Third, Response::Fast);
        rta_t.update(&rec, j, dt, Resolution::Third, Response::Fast);
        m_a.update(&heard, pos, dt);
        m_t.update(&rec, j, dt);
        // The scope's sweep: the 20 ms heard up to now (speed s covers
        // 20 ms x s of track), at the same points.
        let p = ScopeParams { span: params.span * speed.abs(), ..params };
        if speed < 0.0 {
            sc_a.update(&Mirrored { src: &heard, pivot }, 2.0 * pivot as f64 - pos, &p);
        } else {
            sc_a.update(&heard, pos, &p);
        }
        sc_t.update(&rec, j, &params);
        if f < frames - 120 {
            continue;
        }
        if tones {
            for f in TONES {
                let c = col(f * speed.abs());
                let peak = |v: &[f32]| v[c.saturating_sub(3)..(c + 4).min(cols)].iter().copied().fold(f32::MIN, f32::max);
                w.spectrum = w.spectrum.max((peak(&sp_a.current) - peak(&sp_t.current)).abs());
            }
        } else {
            let top = sp_t.current.iter().copied().fold(f32::MIN, f32::max);
            for (c, (a, t)) in sp_a.current.iter().zip(&sp_t.current).enumerate() {
                if *t > top - 40.0 {
                    let d = (a - t).abs();
                    if c >= col(SPECTRUM_LF) {
                        w.spectrum = w.spectrum.max(d);
                    } else {
                        w.spectrum_lf = w.spectrum_lf.max(d);
                    }
                }
            }
        }
        let top = rta_t.level.iter().copied().fold(f32::MIN, f32::max);
        for (a, t) in rta_a.level.iter().zip(&rta_t.level) {
            if *t > top - 30.0 {
                w.bars = w.bars.max((a - t).abs());
            }
        }
        if let (Some(a), Some(t)) = (m_a.momentary, m_t.momentary) {
            w.m = w.m.max((a - t).abs());
        }
        if let (Some(a), Some(t)) = (m_a.short_term, m_t.short_term) {
            w.s = w.s.max((a - t).abs());
        }
        let mut fw = 0.0f32;
        for (a, t) in sc_a.out.iter().zip(&sc_t.out) {
            if (a[0] - t[0]).abs() > fw {
                fw = (a[0] - t[0]).abs();
            }
        }
        w.scope = w.scope.max(fw);
    }
    w
}

pub fn run(file: Option<&std::path::Path>) {
    let mut signals = vec![Arc::new(chord(48000, 20.0))];
    if let Some(f) = file {
        match crate::audio::decode(f) {
            Ok(t) => signals.push(Arc::new(t)),
            Err(e) => eprintln!("{}: {e}", f.display()),
        }
    }
    for t in &signals {
        println!("\n{} ({} Hz) - worst |app - speakers| over 2 s", t.name, t.sample_rate);
        println!("{:>7} {:>9} {:>11} {:>7} {:>7} {:>7} {:>9}", "speed", "SPECTRUM", "(< 150 Hz)", "BARS", "M", "S", "SCOPE");
        // Forwards from the middle; in reverse, back towards it.
        let sr = t.sample_rate as f64;
        let mid = (t.frames() as f64 / 2.0).min(60.0 * sr);
        let tones = t.name == "tone chord";
        for speed in SPEEDS {
            let from = if speed > 0.0 { mid } else { mid + (SECS + 1.0) * sr * 1.1 };
            let w = compare(t, speed, from, tones);
            let scope = 20.0 * (w.scope.max(1e-12) as f64).log10();
            println!(
                "{:>+7.3} {:>9.3} {:>11} {:>7.3} {:>7.3} {:>7.3} {:>9.1}",
                speed, w.spectrum, if tones { "-".into() } else { format!("{:.3}", w.spectrum_lf) }, w.bars, w.m, w.s, scope
            );
        }
    }
}

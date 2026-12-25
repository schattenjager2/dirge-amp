//! `dirge-amp --resample-test`: measure the playback interpolator against
//! the exact answer, with sine tones (a varispeed of a sine is a sine, so
//! the ideal output is known exactly) at speeds a deck can play at.
//!
//! - ARTIFACTS: worst residual over test tones, after removing the ideal
//!   output (fitted in gain and phase), in dB below the tone. Everything the
//!   interpolator adds: images, aliases, table and rounding noise.
//! - 20k: gain at 20 kHz output, dB (passband droop).
//! - ALIAS: tones the speed-up pushes above the output's Nyquist frequency
//!   must vanish; worst level that folds back down, dB below the tone.
//! - ns: cost per output frame (stereo).
//!
//! LINEAR is linear interpolation between neighbouring samples, what Mixxx
//! plays through with keylock off (EngineBufferScaleLinear, no anti-alias
//! filter).

use crate::audio::Track;
use crate::resample::Interpolator;
use std::f64::consts::TAU;
use std::time::Instant;

type Engine<'a> = (&'static str, Box<dyn Fn(&Track, f64, f64) -> (f32, f32) + 'a>);

fn tone(f: f64, sr: f64, n: usize) -> Track {
    let samples = (0..n)
        .flat_map(|i| {
            let v = ((TAU * f * i as f64 / sr).sin() * 0.5) as f32;
            [v, v]
        })
        .collect();
    Track { name: "tone".into(), sample_rate: sr as u32, samples, info: Default::default() }
}

/// Play `t` at `ratio` input frames per output frame from `p0`, `n` output
/// frames; return (residual dB below the tone, gain dB) against the ideal
/// tone at input frequency `f`.
fn measure(e: &dyn Fn(&Track, f64, f64) -> (f32, f32), t: &Track, f: f64, ratio: f64, p0: f64, n: usize) -> (f64, f64) {
    let sr = t.sample_rate as f64;
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let mut out = Vec::with_capacity(n);
    for j in 0..n {
        let p = p0 + j as f64 * ratio;
        let y = e(t, p, ratio).0 as f64;
        let ph = TAU * f * p / sr;
        let (s, c) = (ph.sin(), ph.cos());
        ss += s * s;
        cc += c * c;
        sc += s * c;
        ys += y * s;
        yc += y * c;
        out.push((y, s, c));
    }
    // Least-squares y ≈ a sin + b cos.
    let det = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / det;
    let b = (yc * ss - ys * sc) / det;
    let (mut res, mut sig) = (0.0, 0.0);
    for (y, s, c) in out {
        let fit = a * s + b * c;
        res += (y - fit).powi(2);
        let _ = c;
        sig += (0.5 * s).powi(2);
    }
    let gain = (a * a + b * b).sqrt() / 0.5;
    (10.0 * (res / sig).log10(), 20.0 * gain.log10())
}

/// Output level (dB below the input tone) when the ideal output is silence.
fn leak(e: &dyn Fn(&Track, f64, f64) -> (f32, f32), t: &Track, ratio: f64, p0: f64, n: usize) -> f64 {
    let mut sum = 0.0;
    for j in 0..n {
        let y = e(t, p0 + j as f64 * ratio, ratio).0 as f64;
        sum += y * y;
    }
    10.0 * (sum / n as f64 / 0.125).log10()
}

pub fn run() {
    let new = Interpolator::new();
    let linear = |t: &Track, p: f64, _r: f64| {
        let i = p.floor() as i64;
        let w = (p - i as f64) as f32;
        let (a, b) = (t.frame(i), t.frame(i + 1));
        (a.0 + w * (b.0 - a.0), a.1 + w * (b.1 - a.1))
    };
    let engines: Vec<Engine> = vec![
        ("LINEAR (Mixxx)", Box::new(linear)),
        ("DIRGE", Box::new(|t: &Track, p: f64, r: f64| new.at(t, p, r))),
    ];

    for &(sr_in, sr_out) in &[(44100.0, 44100.0), (48000.0, 48000.0), (44100.0, 48000.0)] {
        println!("\n{} kHz file -> {} kHz output", sr_in / 1000.0, sr_out / 1000.0);
        println!("{:<20} {:>8} {:>10} {:>8} {:>8} {:>6}", "", "speed", "ARTIFACTS", "20k", "ALIAS", "ns");
        let step = sr_in / sr_out;
        let speeds: &[f64] = if sr_in == sr_out { &[0.92, 0.96, 0.999, 1.0, 1.001, 1.04, 1.08, 1.5, 2.0, 4.0] } else { &[1.0, 1.08] };
        for &speed in speeds {
            let ratio = step * speed;
            // Track long enough for the run plus the widest kernel.
            let n_out = 16384;
            let len = ((n_out as f64 * ratio) as usize + 4000).max(20000);
            // At 1x, start half a sample off the grid (as after a scratch);
            // otherwise anywhere.
            let p0 = 2000.37;
            for (name, e) in &engines {
                let mut worst = f64::NEG_INFINITY;
                let mut g20 = f64::NAN;
                for &fo in &[100.0, 1000.0, 5000.0, 10000.0, 15000.0, 19000.0, 20000.0] {
                    // Output tone fo at sr_out comes from input tone fo / speed.
                    let fi = fo / speed;
                    if fi >= sr_in / 2.0 {
                        continue;
                    }
                    let t = tone(fi, sr_in, len);
                    let (res, gain) = measure(e.as_ref(), &t, fi, ratio, p0, n_out);
                    if fo == 20000.0 {
                        g20 = gain;
                    } else {
                        worst = worst.max(res);
                    }
                }
                // Tones landing above the output's Nyquist (and below the input's).
                let mut alias = f64::NEG_INFINITY;
                // Output frequencies from just above the output's Nyquist to
                // the top of what the input holds, played at this speed.
                let (from, to) = (sr_out / 2.0 * 1.002, sr_in / 2.0 * 0.998 * speed);
                for k in 0..6 {
                    if to <= from {
                        break;
                    }
                    let fo = from + (to - from) * k as f64 / 5.0;
                    let fi = fo / speed;
                    let t = tone(fi, sr_in, len);
                    alias = alias.max(leak(e.as_ref(), &t, ratio, p0, n_out));
                }
                let t = tone(1000.0, sr_in, len);
                let t0 = Instant::now();
                let mut acc = 0.0f32;
                for j in 0..n_out {
                    acc += e(&t, p0 + j as f64 * ratio, ratio).0;
                }
                let ns = t0.elapsed().as_nanos() as f64 / n_out as f64;
                std::hint::black_box(acc);
                let a = if alias.is_finite() { format!("{alias:.0}") } else { "-".into() };
                println!("{name:<20} {speed:>8.3} {worst:>10.1} {g20:>8.2} {a:>8} {ns:>6.0}");
            }
        }
    }
}

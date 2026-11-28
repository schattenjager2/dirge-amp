//! Signal analysis. Everything here reads directly from the decoded track at an
//! exact playback position; nothing depends on frame timing or audio callbacks.

use std::f64::consts::PI;
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::audio::Track;

pub const F_MIN: f32 = 20.0;
pub const F_MAX: f32 = 20_000.0;
pub const DB_TOP: f32 = 0.0;
pub const DB_BOTTOM: f32 = -90.0;

/// Band-limited (Lanczos-3) interpolation of the stereo signal at a fractional
/// frame position. This reconstructs the waveform between samples the way a DAC
/// would, so the scope beam traces a smooth analog-like path.
pub fn sample_at(track: &Track, pos: f64) -> (f32, f32) {
    let base = pos.floor();
    let frac = pos - base;
    let base = base as i64;
    if frac == 0.0 {
        return track.frame(base);
    }
    let (mut l, mut r, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
    for k in -2..=3i64 {
        let x = frac - k as f64;
        let w = sinc(x) * sinc(x / 3.0);
        let (sl, sr) = track.frame(base + k);
        l += sl as f64 * w;
        r += sr as f64 * w;
        wsum += w;
    }
    ((l / wsum) as f32, (r / wsum) as f32)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) }
}

/// Pearson correlation of L and R over the `len` frames ending at `pos`.
/// +1 = mono, 0 = uncorrelated/wide, -1 = out of phase.
pub fn correlation(track: &Track, pos: f64, len: usize) -> f32 {
    let end = pos as i64;
    let (mut lr, mut ll, mut rr) = (0.0f64, 0.0f64, 0.0f64);
    for i in (end - len as i64)..end {
        let (l, r) = track.frame(i);
        let (l, r) = (l as f64, r as f64);
        lr += l * r;
        ll += l * l;
        rr += r * r;
    }
    let d = (ll * rr).sqrt();
    if d < 1e-12 { 0.0 } else { (lr / d) as f32 }
}

/// Fill `out` with a dual-trace oscilloscope view: `n` evenly spaced (L, R)
/// points spanning `span` frames and ending at or just before `pos`.
///
/// Free-running, the window simply ends at `pos`, so the trace moves every
/// frame. Triggered, the window start snaps to the steepest rising zero
/// crossing of the low-passed mid signal in the preceding `search` frames,
/// which holds periodic content still on screen.
pub fn scope(track: &Track, pos: f64, span: f64, n: usize, trigger: bool, out: &mut Vec<[f32; 2]>) {
    let mut start = pos - span;
    if trigger {
        if let Some(t) = find_trigger(track, start, (track.sample_rate as f64 * 0.03).min(span * 2.0)) {
            start = t;
        }
    }
    out.clear();
    let step = span / (n - 1) as f64;
    for i in 0..n {
        let (l, r) = sample_at(track, start + i as f64 * step);
        out.push([l, r]);
    }
}

fn find_trigger(track: &Track, at: f64, search: f64) -> Option<f64> {
    // Centered moving average (no delay) as a gentle low-pass, so hi-hats and
    // noise don't create spurious crossings.
    const HALF: i64 = 12;
    let end = at.floor() as i64;
    let begin = end - search as i64;
    if begin - HALF < 0 {
        return None;
    }
    let mid = |i: i64| {
        let (l, r) = track.frame(i);
        (l + r) * 0.5
    };
    let mut sum: f32 = (begin - 1 - HALF..=begin - 1 + HALF).map(mid).sum();
    let mut prev = sum;
    let mut best: Option<(f32, f64)> = None;
    for i in begin..=end {
        sum += mid(i + HALF) - mid(i - 1 - HALF);
        if prev < 0.0 && sum >= 0.0 {
            let slope = sum - prev;
            if best.is_none_or(|(s, _)| slope > s) {
                let frac = -prev / slope;
                best = Some((slope, (i - 1) as f64 + frac as f64));
            }
        }
        prev = sum;
    }
    best.map(|(_, t)| t)
}

/// FFT spectrum analyzer, log-frequency, dBFS-calibrated: a full-scale sine
/// reads 0 dB (before tilt).
pub struct Spectrum {
    window_len: usize,
    fft_len: usize, // window_len * zero-pad factor; zero-padding interpolates the spectrum
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    amp_scale: f32,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    bin_db: Vec<f32>,
    sample_rate: u32,
    /// Per display column: current (ballistics applied) and peak-hold dB.
    pub current: Vec<f32>,
    pub peak: Vec<f32>,
    peak_age: Vec<f32>,
    raw: Vec<f32>,
    /// Display tilt in dB per octave around 1 kHz (4.5 makes typical music read flat).
    pub tilt: f32,
    /// Fractional-octave smoothing bandwidth in octaves (0 = off). Averages power,
    /// so noise reads as its true band level; narrow tones read lower.
    pub smoothing: f32,
    power_prefix: Vec<f64>,
}

impl Spectrum {
    pub fn new(window_len: usize, pad: usize, columns: usize) -> Self {
        let fft_len = window_len * pad;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(fft_len);
        // 4-term Blackman-Harris: ~92 dB sidelobe rejection, so the noise floor
        // you see is the music's, not the window's leakage.
        let window: Vec<f32> = (0..window_len)
            .map(|i| {
                let x = 2.0 * PI * i as f64 / (window_len - 1) as f64;
                (0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos())
                    as f32
            })
            .collect();
        let wsum: f32 = window.iter().sum();
        Self {
            window_len,
            fft_len,
            input: fft.make_input_vec(),
            output: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            bin_db: vec![DB_BOTTOM; fft_len / 2 + 1],
            fft,
            window,
            amp_scale: 2.0 / wsum,
            sample_rate: 0,
            current: vec![DB_BOTTOM; columns],
            peak: vec![DB_BOTTOM; columns],
            peak_age: vec![0.0; columns],
            raw: vec![DB_BOTTOM; columns],
            tilt: 4.5,
            smoothing: 0.0,
            power_prefix: vec![0.0; fft_len / 2 + 2],
        }
    }

    pub fn reset(&mut self) {
        self.current.fill(DB_BOTTOM);
        self.peak.fill(DB_BOTTOM);
        self.peak_age.fill(0.0);
    }

    /// Analyze the window centered on `pos` and update display columns.
    /// `dt` is the time since the last update (seconds), for ballistics.
    pub fn update(&mut self, track: &Track, pos: f64, dt: f32) {
        self.sample_rate = track.sample_rate;
        let start = pos as i64 - self.window_len as i64 / 2;
        for (i, w) in self.window.iter().enumerate() {
            let (l, r) = track.frame(start + i as i64);
            self.input[i] = 0.5 * (l + r) * w;
        }
        self.input[self.window_len..].fill(0.0);
        self.fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .expect("fft");
        let mut acc = 0.0f64;
        for (i, (db, c)) in self.bin_db.iter_mut().zip(&self.output).enumerate() {
            let amp = c.norm() * self.amp_scale;
            *db = 20.0 * (amp + 1e-10).log10();
            self.power_prefix[i] = acc;
            acc += (amp as f64) * (amp as f64);
        }
        self.power_prefix[self.bin_db.len()] = acc;

        let cols = self.current.len();
        let hz_per_bin = self.sample_rate as f32 / self.fft_len as f32;
        let ratio = F_MAX / F_MIN;
        let nbins = self.bin_db.len();
        for c in 0..cols {
            let f_lo = F_MIN * ratio.powf(c as f32 / cols as f32);
            let f_hi = F_MIN * ratio.powf((c + 1) as f32 / cols as f32);
            let f_mid = (f_lo * f_hi).sqrt();
            let b_lo = f_lo / hz_per_bin;
            let b_hi = f_hi / hz_per_bin;
            let half = 2f32.powf(self.smoothing * 0.5);
            let band_bins = f_mid * (half - 1.0 / half) / hz_per_bin;
            let v = if self.smoothing > 0.0 && band_bins >= 3.0 {
                // Mean power over the smoothing band (at least one column wide).
                // Narrower than a few bins, the interpolated path below is smoother.
                let a = ((f_mid / half).min(f_lo) / hz_per_bin).round() as usize;
                let b = (((f_mid * half).max(f_hi) / hz_per_bin).round() as usize).min(nbins - 1);
                let b = b.max(a);
                let p = (self.power_prefix[b + 1] - self.power_prefix[a]) / (b + 1 - a) as f64;
                10.0 * (p + 1e-20).log10() as f32
            } else if b_hi - b_lo >= 1.0 {
                // Column spans several bins: show the strongest.
                let a = b_lo.ceil() as usize;
                let b = (b_hi.floor() as usize).min(nbins - 1);
                self.bin_db[a..=b.max(a)].iter().copied().fold(f32::MIN, f32::max)
            } else {
                catmull_rom(&self.bin_db, f_mid / hz_per_bin)
            };
            self.raw[c] = v + self.tilt * (f_mid / 1000.0).log2();
        }

        // Ballistics: instant attack, fast exponential release; peak hold 1 s then
        // falls at 12 dB/s.
        let rel = 1.0 - (-dt / 0.060).exp();
        for c in 0..cols {
            let v = self.raw[c].max(DB_BOTTOM - 10.0);
            let cur = &mut self.current[c];
            *cur = if v > *cur { v } else { *cur + (v - *cur) * rel };
            if v >= self.peak[c] {
                self.peak[c] = v;
                self.peak_age[c] = 0.0;
            } else {
                self.peak_age[c] += dt;
                if self.peak_age[c] > 1.0 {
                    self.peak[c] = (self.peak[c] - 12.0 * dt).max(v);
                }
            }
        }
    }
}

fn catmull_rom(v: &[f32], x: f32) -> f32 {
    let i = x.floor() as isize;
    let t = x - i as f32;
    let g = |k: isize| v[(k.clamp(0, v.len() as isize - 1)) as usize];
    let (p0, p1, p2, p3) = (g(i - 1), g(i), g(i + 1), g(i + 2));
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t * t * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, sr: u32, secs: f32) -> Track {
        let n = (sr as f32 * secs) as usize;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin();
            samples.extend_from_slice(&[v, v]);
        }
        Track { name: "test".into(), sample_rate: sr, samples }
    }

    #[test]
    fn full_scale_calibration() {
        for (amp, want) in [(1.0f32, 0.0f32), (0.25, -12.04), (0.01, -40.0)] {
            let t = sine(1000.0, amp, 48000, 1.0);
            let mut s = Spectrum::new(8192, 4, 1600);
            s.tilt = 0.0;
            s.update(&t, 24000.0, 1.0);
            let peak = s.current.iter().copied().fold(f32::MIN, f32::max);
            println!("amp {amp}: peak {peak:.2} dB (want {want:.2})");
            assert!((peak - want).abs() < 0.1, "amp {amp}: got {peak}, want {want}");
        }
    }
}

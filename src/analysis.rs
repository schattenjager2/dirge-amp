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

/// Anything that can supply stereo frames by absolute track index: the
/// decoded track itself, or a filtered excerpt of it.
pub trait Frames {
    fn frame(&self, i: i64) -> (f32, f32);
}

impl Frames for Track {
    fn frame(&self, i: i64) -> (f32, f32) {
        Track::frame(self, i)
    }
}

/// Audio with a sample rate: what the analyzers take.
pub trait Audio: Frames {
    /// Frames per second as heard: the file's rate times the speed it's
    /// playing at. Playing a recording at speed s is exactly the recording
    /// stretched in time, so analyzing the file as if its rate were
    /// rate x s gives exactly what analyzing the speakers' output would.
    fn rate(&self) -> f64;
    /// The playback speed it's heard at (rate / the file's own rate).
    fn speed(&self) -> f64 {
        1.0
    }
    /// Frequency (Hz, as heard) above which the speakers get nothing.
    fn limit(&self) -> f64 {
        f64::INFINITY
    }
}

impl Audio for Track {
    fn rate(&self) -> f64 {
        self.sample_rate as f64
    }
}

/// The track as the speakers gave it: its audio up to frame `end`, silence
/// from there on. While the output is silent (paused, or a hand holding
/// the record still), the analyzers are fed this on a clock that keeps
/// running, so they settle the way they would after the music stops in a
/// file: meters fall, filters ring down, the beam collapses.
///
/// `rate` is the rate it's heard at: the file's rate times the playback
/// speed (see Audio::rate).
///
/// `limit`: when the playback filter is in the path (any speed but 1x, or
/// a device at another rate), the frequency (Hz, as heard) above which the
/// speakers get nothing (resample::heard_limit); infinite when bit-exact.
pub struct Heard<'a> {
    pub track: &'a Track,
    pub end: i64,
    pub rate: f64,
    pub limit: f64,
    /// The tracks spliced before and after it on the tape, where the
    /// player has them: a window reaching across a join reads on into the
    /// neighbour, as the speakers do, rather than into silence.
    pub before: Option<&'a Track>,
    pub after: Option<&'a Track>,
}

impl Frames for Heard<'_> {
    fn frame(&self, i: i64) -> (f32, f32) {
        let n = self.track.frames() as i64;
        if i >= self.end {
            (0.0, 0.0)
        } else if i < 0 {
            self.before.map_or((0.0, 0.0), |t| t.frame(t.frames() as i64 + i))
        } else if i >= n {
            self.after.map_or((0.0, 0.0), |t| t.frame(i - n))
        } else {
            self.track.frame(i)
        }
    }
}

impl Audio for Heard<'_> {
    fn rate(&self) -> f64 {
        self.rate
    }
    fn speed(&self) -> f64 {
        self.rate / self.track.sample_rate as f64
    }
    fn limit(&self) -> f64 {
        self.limit
    }
}

/// Audio heard backwards (the record running in reverse), with time put
/// back in the order it was heard: frame i is the source's frame
/// 2 * pivot - i. A position m here is track position 2 * pivot - m; as
/// the record runs back, m runs forward.
pub struct Mirrored<'a, A: Audio + ?Sized> {
    pub src: &'a A,
    pub pivot: i64,
}

impl<A: Audio + ?Sized> Frames for Mirrored<'_, A> {
    fn frame(&self, i: i64) -> (f32, f32) {
        self.src.frame(2 * self.pivot - i)
    }
}

impl<A: Audio + ?Sized> Audio for Mirrored<'_, A> {
    fn rate(&self) -> f64 {
        self.src.rate()
    }
    fn speed(&self) -> f64 {
        self.src.speed()
    }
    fn limit(&self) -> f64 {
        self.src.limit()
    }
}

/// A stretch of (possibly processed) audio, addressed by absolute track index.
pub struct Excerpt {
    pub start: i64,
    pub data: Vec<[f32; 2]>,
}

impl Frames for Excerpt {
    fn frame(&self, i: i64) -> (f32, f32) {
        let j = i - self.start;
        if j < 0 || j as usize >= self.data.len() {
            return (0.0, 0.0);
        }
        let f = self.data[j as usize];
        (f[0], f[1])
    }
}

/// Band-limited (Lanczos-3) interpolation of the stereo signal at a fractional
/// frame position. This reconstructs the waveform between samples the way a DAC
/// would, so the scope beam traces a smooth analog-like path.
pub fn sample_at<S: Frames + ?Sized>(track: &S, pos: f64) -> (f32, f32) {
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
pub fn correlation<S: Frames + ?Sized>(track: &S, pos: f64, len: usize) -> f32 {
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

/// Where a scope sweep of `span` frames ending at `pos` should start.
///
/// Free-running, the window simply ends at `pos`, so the trace moves every
/// frame. Triggered, the start snaps to the steepest rising zero crossing of
/// the low-passed mid signal of `src` in the preceding 30 ms, which holds
/// periodic content still on screen.
pub fn sweep_start<S: Frames + ?Sized>(src: &S, sample_rate: f64, pos: f64, span: f64, trigger: bool) -> f64 {
    let start = pos - span;
    if trigger {
        if let Some(t) = find_trigger(src, start, trigger_search(sample_rate, span)) {
            return t;
        }
    }
    start
}

/// How far back (frames) the trigger looks for a crossing.
pub fn trigger_search(sample_rate: f64, span: f64) -> f64 {
    (sample_rate * 0.03).min(span * 2.0)
}

fn find_trigger<S: Frames + ?Sized>(track: &S, at: f64, search: f64) -> Option<f64> {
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

/// Three-band crossover, like a DJ mixer's EQ split.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crossover {
    pub low_hz: f32,
    pub high_hz: f32,
}

/// Split `[from, to)` of the track into (low, mid, high) excerpts.
///
/// Low and high are 2nd-order Butterworth filters run forward then backward
/// (zero phase: no time shift, so band waveforms line up exactly with the
/// full signal; -6 dB at each crossover). Mid is the remainder, so the three
/// bands always sum back to the original exactly. Callers pass a range padded
/// beyond what they display so the filters have settled.
pub fn split_bands<A: Audio + ?Sized>(track: &A, from: i64, to: i64, xo: Crossover) -> [Excerpt; 3] {
    let n = (to - from).max(0) as usize;
    let sr = track.rate();
    let mut low = Excerpt { start: from, data: Vec::with_capacity(n) };
    let mut mid = Excerpt { start: from, data: Vec::with_capacity(n) };
    let mut high = Excerpt { start: from, data: Vec::with_capacity(n) };
    let lp = Biquad::lowpass(xo.low_hz as f64, sr);
    let hp = Biquad::highpass(xo.high_hz as f64, sr);
    let mut x = vec![0.0f64; n];
    let mut lo = vec![0.0f64; n];
    let mut hi = vec![0.0f64; n];
    for ch in 0..2 {
        for (i, v) in x.iter_mut().enumerate() {
            let (l, r) = track.frame(from + i as i64);
            *v = if ch == 0 { l } else { r } as f64;
        }
        lp.filtfilt(&x, &mut lo);
        hp.filtfilt(&x, &mut hi);
        for i in 0..n {
            let m = x[i] - lo[i] - hi[i];
            if ch == 0 {
                low.data.push([lo[i] as f32, 0.0]);
                mid.data.push([m as f32, 0.0]);
                high.data.push([hi[i] as f32, 0.0]);
            } else {
                low.data[i][1] = lo[i] as f32;
                mid.data[i][1] = m as f32;
                high.data[i][1] = hi[i] as f32;
            }
        }
    }
    [low, mid, high]
}

/// RBJ-cookbook biquad, Butterworth Q.
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn lowpass(f: f64, sr: f64) -> Self {
        let (c, alpha) = Self::prewarp(f, sr);
        Self::norm([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
    }

    fn highpass(f: f64, sr: f64) -> Self {
        let (c, alpha) = Self::prewarp(f, sr);
        Self::norm([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
    }

    fn prewarp(f: f64, sr: f64) -> (f64, f64) {
        let w0 = 2.0 * PI * (f / sr).clamp(1e-6, 0.49);
        (w0.cos(), w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2))
    }

    fn norm(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { b: [b[0] / a[0], b[1] / a[0], b[2] / a[0]], a: [a[1] / a[0], a[2] / a[0]] }
    }

    fn run(&self, x: impl Iterator<Item = f64>, mut out: impl FnMut(f64)) {
        let (mut z1, mut z2) = (0.0, 0.0);
        for v in x {
            let y = self.b[0] * v + z1;
            z1 = self.b[1] * v - self.a[0] * y + z2;
            z2 = self.b[2] * v - self.a[1] * y;
            out(y);
        }
    }

    /// Forward then backward: squared magnitude, zero phase.
    fn filtfilt(&self, x: &[f64], y: &mut [f64]) {
        let mut i = 0;
        self.run(x.iter().copied(), |v| {
            y[i] = v;
            i += 1;
        });
        let fwd = y.to_vec();
        let mut i = y.len();
        self.run(fwd.into_iter().rev(), |v| {
            i -= 1;
            y[i] = v;
        });
    }
}

/// FFT spectrum analyzer, log-frequency, dBFS-calibrated: a full-scale sine
/// reads 0 dB (before tilt).
/// 4-term Blackman-Harris window of `n` points: ~92 dB sidelobe rejection,
/// so the noise floor you see is the music's, not the window's leakage.
pub(crate) fn blackman_harris(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let x = 2.0 * PI * i as f64 / (n - 1) as f64;
            (0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos()) as f32
        })
        .collect()
}

/// Frames of track in an analysis window of `base` frames at 1x, at playback
/// speed `speed`: the window spans the same heard time at any speed (so the
/// same frequency resolution), up to the FFT's length.
pub(crate) fn heard_window(base: usize, speed: f64, fft_len: usize) -> usize {
    ((base as f64 * speed).round() as usize).clamp(16, fft_len)
}

pub struct Spectrum {
    /// Window length at 1x; at speed s it spans window_len x s frames of
    /// track (the same heard time), zero-padded to fft_len.
    window_len: usize,
    fft_len: usize, // window_len * zero-pad factor; zero-padding interpolates the spectrum
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    amp_scale: f32,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    bin_db: Vec<f32>,
    sample_rate: f64,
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
        let window = blackman_harris(window_len);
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
            sample_rate: 0.0,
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
    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, dt: f32) {
        self.sample_rate = track.rate();
        let limit = track.limit();
        let n = heard_window(self.window_len, track.speed(), self.fft_len);
        if n != self.window.len() {
            self.window = blackman_harris(n);
            self.amp_scale = 2.0 / self.window.iter().sum::<f32>();
        }
        let start = pos as i64 - n as i64 / 2;
        for (i, w) in self.window.iter().enumerate() {
            let (l, r) = track.frame(start + i as i64);
            self.input[i] = 0.5 * (l + r) * w;
        }
        self.input[n..].fill(0.0);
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
        let hz_per_bin = (self.sample_rate / self.fft_len as f64) as f32;
        let ratio = F_MAX / F_MIN;
        let nbins = self.bin_db.len();
        for c in 0..cols {
            let f_lo = F_MIN * ratio.powf(c as f32 / cols as f32);
            let f_hi = F_MIN * ratio.powf((c + 1) as f32 / cols as f32);
            let f_mid = (f_lo * f_hi).sqrt();
            let b_lo = f_lo / hz_per_bin;
            let b_hi = f_hi / hz_per_bin;
            if b_lo >= (nbins - 1) as f32 || f_lo as f64 >= limit {
                // Above the Nyquist frequency of what's heard (the record
                // turning slowly), or above the playback filter: there's
                // nothing there.
                self.raw[c] = DB_BOTTOM;
                continue;
            }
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

pub(crate) fn catmull_rom(v: &[f32], x: f32) -> f32 {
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
        Track { name: "test".into(), sample_rate: sr, samples, info: Default::default() }
    }

    /// Bands: right band gets the energy, -6 dB at a crossover, zero phase,
    /// and the three bands sum back to the original.
    #[test]
    fn crossover_bands() {
        let xo = Crossover { low_hz: 246.0, high_hz: 2484.0 };
        let sr = 48000;
        let rms = |e: &Excerpt, a: usize, b: usize| {
            (e.data[a..b].iter().map(|f| (f[0] as f64).powi(2)).sum::<f64>() / (b - a) as f64).sqrt()
        };
        for (freq, want) in [(50.0, [1.0, 0.0, 0.0]), (1000.0, [0.0, 1.0, 0.0]), (10000.0, [0.0, 0.0, 1.0])] {
            let t = sine(freq, 1.0, sr, 1.0);
            let bands = split_bands(&t, 0, 48000, xo);
            let full = std::f64::consts::FRAC_1_SQRT_2;
            for (b, w) in bands.iter().zip(want) {
                let got = rms(b, 12000, 36000) / full;
                println!("{freq} Hz: band level {got:.3} (want ~{w})");
                assert!((got - w).abs() < 0.12, "{freq} Hz: got {got}, want {w}");
            }
            for i in 0..48000 {
                let s: f32 = bands.iter().map(|b| b.data[i][0]).sum();
                assert!((s - t.samples[i * 2]).abs() < 1e-4);
            }
        }
        // At the low crossover the low band is at -6 dB (half amplitude) and in phase.
        let t = sine(246.0, 1.0, sr, 1.0);
        let low = &split_bands(&t, 0, 48000, xo)[0];
        let ratio = rms(low, 12000, 36000) / std::f64::consts::FRAC_1_SQRT_2;
        println!("low band at 246 Hz: {:.3}", ratio);
        assert!((ratio - 0.5).abs() < 0.03);
        let lag = (20000..20200).map(|i| (low.data[i][0] as f64) * t.samples[i * 2] as f64).sum::<f64>();
        assert!(lag > 0.0, "low band should be in phase with the input");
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

    /// Varispeed: a 1000/1.08 Hz tone heard at 1.08x is a 1 kHz tone. The
    /// spectrum of the file at the heard rate puts the same peak in the same
    /// column at the same level as a real 1 kHz tone at 1x.
    #[test]
    fn spectrum_hears_varispeed() {
        let sr = 48000;
        for s in [0.92f32, 1.08] {
            let t = sine(1000.0 / s, 0.5, sr, 1.0);
            let heard = Heard { track: &t, end: i64::MAX, rate: sr as f64 * s as f64, limit: f64::INFINITY, before: None, after: None };
            let mut a = Spectrum::new(8192, 4, 1600);
            a.tilt = 0.0;
            a.update(&heard, 24000.0, 1.0);
            let r = sine(1000.0, 0.5, sr, 1.0);
            let mut b = Spectrum::new(8192, 4, 1600);
            b.tilt = 0.0;
            b.update(&r, 24000.0, 1.0);
            let peak = |s: &Spectrum| s.current.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).map(|(i, &v)| (i, v)).unwrap();
            let ((ia, va), (ib, vb)) = (peak(&a), peak(&b));
            println!("speed {s}: column {ia} {va:.2} dB, 1 kHz at 1x: column {ib} {vb:.2} dB");
            assert!(ia.abs_diff(ib) <= 1 && (va - vb).abs() < 0.1);
        }
    }

    /// At a crawl (0.06x, a hand moving the record slowly) the heard Nyquist
    /// frequency is ~1.4 kHz: the spectrum shows nothing above it.
    #[test]
    fn spectrum_at_a_crawl() {
        let t = sine(10000.0, 0.5, 48000, 1.0);
        let heard = Heard { track: &t, end: i64::MAX, rate: 48000.0 * 0.06, limit: f64::INFINITY, before: None, after: None };
        let mut a = Spectrum::new(8192, 4, 1600);
        a.update(&heard, 24000.0, 1.0);
        // 10 kHz in the file is heard at 600 Hz; 5 kHz and up is empty.
        let col = |f: f32| ((f / F_MIN).ln() / (F_MAX / F_MIN).ln() * 1600.0) as usize;
        assert!(a.current[col(5000.0)..].iter().all(|&v| v <= DB_BOTTOM));
        assert!(a.current[col(600.0)] > -20.0);
    }
}

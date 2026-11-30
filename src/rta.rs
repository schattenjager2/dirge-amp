//! Real-time analyzer: fractional-octave band levels, as on hardware RTAs.
//!
//! - Bands are the IEC 61260 / ISO 266 base-10 series: midband frequencies
//!   1000 * 10^(3x/10) for octaves, 1000 * 10^(x/10) for third octaves, with
//!   edges at the midband * 10^(±b/20) (b = 3 or 1).
//! - Each band is a 6th-order Butterworth band-pass (three biquads, bilinear
//!   transform with prewarped edges), normalized to unity gain at midband.
//!   A band whose upper edge is past Nyquist becomes a 6th-order high-pass at
//!   its lower edge: it measures all of the band the file can contain.
//! - Band power is time-weighted per IEC 61672: the squared signal through a
//!   one-pole low-pass, τ = 125 ms (Fast) or 1 s (Slow).
//! - Level is the mid signal (L+R)/2, calibrated like the spectrum analyzer:
//!   a full-scale sine reads 0 dB in its band. Stereo position is the power
//!   balance between the R and L band signals.
//! - Peak hold: the highest level is held for PEAK_HOLD_S, then released at
//!   PEAK_FALL_DB_S.
//!
//! Filters run on every sample between frames (f64, transposed direct form
//! II), so no audio is skipped. After a seek, the filters and the time
//! weighting are warmed up on the audio just before the new position.

use realfft::num_complex::Complex64;

use crate::analysis::Audio;

pub const PEAK_HOLD_S: f32 = 1.5;
pub const PEAK_FALL_DB_S: f32 = 20.0;
pub const SILENT_DB: f32 = -200.0;

/// Display scale: 0 to -60 dB in 1.5 dB segments.
pub const DB_TOP: f32 = 0.0;
pub const DB_BOTTOM: f32 = -60.0;
pub const DB_STEP: f32 = 1.5;

/// The segment field inside the panel `r` (gutters for the dB scale at left
/// and band labels below); `unit` is canvas px per 4K px.
pub fn field(r: [f32; 4], unit: f32) -> [f32; 4] {
    let (l, rt, t, b) = (110.0 * unit, 44.0 * unit, 44.0 * unit, 76.0 * unit);
    [r[0] + l, r[1] + t, r[2] - l - rt, r[3] - t - b]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resolution {
    Third,
    Octave,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Response {
    Fast,
    Slow,
}

impl Resolution {
    pub const ALL: [Resolution; 2] = [Resolution::Third, Resolution::Octave];
}

impl Response {
    pub const ALL: [Response; 2] = [Response::Fast, Response::Slow];

    pub fn tau(self) -> f64 {
        match self {
            Response::Fast => 0.125,
            Response::Slow => 1.0,
        }
    }
}

/// Nominal midband labels (ISO 266), lowest first.
const THIRD_NAMES: [&str; 31] = [
    "20", "25", "31.5", "40", "50", "63", "80", "100", "125", "160", "200", "250", "315", "400", "500", "630",
    "800", "1k", "1.25k", "1.6k", "2k", "2.5k", "3.15k", "4k", "5k", "6.3k", "8k", "10k", "12.5k", "16k", "20k",
];
const OCTAVE_NAMES: [&str; 10] = ["31.5", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];

/// (exact midband Hz, nominal label, is an octave center) for each band.
pub fn bands(res: Resolution) -> Vec<(f64, &'static str, bool)> {
    match res {
        // x = -17 (20 Hz) ..= 13 (20 kHz); octave centers are x ≡ 0 mod 3.
        Resolution::Third => (-17..=13)
            .zip(THIRD_NAMES)
            .map(|(x, n)| (1000.0 * 10f64.powf(x as f64 / 10.0), n, x % 3 == 0))
            .collect(),
        Resolution::Octave => (-5..=4)
            .zip(OCTAVE_NAMES)
            .map(|(x, n)| (1000.0 * 10f64.powf(3.0 * x as f64 / 10.0), n, true))
            .collect(),
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn response(&self, w: f64) -> f64 {
        let z1 = Complex64::from_polar(1.0, -w);
        let z2 = z1 * z1;
        let num = self.b[0] + z1 * self.b[1] + z2 * self.b[2];
        let den = 1.0 + z1 * self.a[0] + z2 * self.a[1];
        (num / den).norm()
    }
}

/// Bilinear map of an s-plane pole (rad/s) to z.
fn to_z(s: Complex64, fs: f64) -> Complex64 {
    (2.0 * fs + s) / (2.0 * fs - s)
}

fn prewarp(f: f64, fs: f64) -> f64 {
    2.0 * fs * (std::f64::consts::PI * f / fs).tan()
}

/// 3rd-order Butterworth prototype poles in the upper half plane (and -1).
fn prototype() -> [Complex64; 2] {
    [Complex64::from_polar(1.0, 2.0 * std::f64::consts::PI / 3.0), Complex64::new(-1.0, 0.0)]
}

/// 6th-order Butterworth band-pass [fl, fh], unity gain at the midband.
fn bandpass(fl: f64, fh: f64, fs: f64) -> [Biquad; 3] {
    let (wl, wh) = (prewarp(fl, fs), prewarp(fh, fs));
    let (w0, bw) = ((wl * wh).sqrt(), wh - wl);
    let [pc, pr] = prototype();
    // Each prototype pole p maps to the roots of s² - p·B·s + w0² = 0.
    let roots = |p: Complex64| {
        let d = (p * p * bw * bw - 4.0 * w0 * w0).sqrt();
        [(p * bw + d) * 0.5, (p * bw - d) * 0.5]
    };
    let [s1, s2] = roots(pc);
    let s3 = roots(pr).into_iter().find(|s| s.im > 0.0).unwrap_or(roots(pr)[0]);
    let mut out = [s1, s2, s3].map(|s| {
        // Zeros at s = 0 and s = ∞ map to z = 1 and z = -1.
        let z = to_z(s, fs);
        Biquad { b: [1.0, 0.0, -1.0], a: [-2.0 * z.re, z.norm_sqr()] }
    });
    let wc = 2.0 * (w0 / (2.0 * fs)).atan();
    let g: f64 = out.iter().map(|q| q.response(wc)).product();
    out[0].b.iter_mut().for_each(|b| *b /= g);
    out
}

/// 6th-order Butterworth high-pass at fc, unity gain at Nyquist.
fn highpass(fc: f64, fs: f64) -> [Biquad; 3] {
    let wc = prewarp(fc, fs);
    let [pc, pr] = prototype();
    // Low-pass to high-pass: s -> wc / s, so each pole p becomes wc / p.
    let s = wc / pc;
    let z = to_z(s, fs);
    let pair = Biquad { b: [1.0, -2.0, 1.0], a: [-2.0 * z.re, z.norm_sqr()] };
    let zr = to_z(wc / pr, fs).re;
    let first = Biquad { b: [1.0, -1.0, 0.0], a: [-zr, 0.0] };
    let mut out = [pair, first, Biquad { b: [1.0, 0.0, 0.0], a: [0.0, 0.0] }];
    let g: f64 = out.iter().map(|q| q.response(std::f64::consts::PI)).product();
    out[0].b.iter_mut().for_each(|b| *b /= g);
    out
}

/// One band: its filter, and filter state for L and R.
struct Band {
    f: [Biquad; 3],
    st: [[[f64; 2]; 3]; 2],
    /// Time-weighted power of L, R and mid band signals.
    pow: [f64; 3],
}

impl Band {
    #[inline]
    fn run(&mut self, c: usize, x: f64) -> f64 {
        let mut v = x;
        for (q, s) in self.f.iter().zip(self.st[c].iter_mut()) {
            let y = q.b[0] * v + s[0];
            s[0] = q.b[1] * v - q.a[0] * y + s[1];
            s[1] = q.b[2] * v - q.a[1] * y;
            v = y;
        }
        v
    }
}

pub struct Rta {
    config: Option<(u32, Resolution)>,
    bands: Vec<Band>,
    /// Next track frame to process.
    next: Option<i64>,
    /// Total weight of the history the time weighting has seen (→ 1). After
    /// a seek only a few time constants are replayed; dividing by this makes
    /// the reading the weighted mean of what was seen instead of a value
    /// still rising from zero.
    weight: f64,
    /// Per band: level (dB), peak hold (dB), stereo position (-1..1).
    pub level: Vec<f32>,
    pub peak: Vec<f32>,
    pub pan: Vec<f32>,
    peak_age: Vec<f32>,
}

impl Rta {
    pub fn new() -> Self {
        Self {
            config: None,
            bands: Vec::new(),
            next: None,
            weight: 0.0,
            level: Vec::new(),
            peak: Vec::new(),
            pan: Vec::new(),
            peak_age: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.next = None;
    }

    fn build(&mut self, sr: u32, res: Resolution) {
        let fs = sr as f64;
        let half = match res {
            Resolution::Third => 10f64.powf(1.0 / 20.0),
            Resolution::Octave => 10f64.powf(3.0 / 20.0),
        };
        self.bands = bands(res)
            .into_iter()
            .map(|(fm, _, _)| {
                let (fl, fh) = (fm / half, fm * half);
                let f = if fh < 0.45 * fs { bandpass(fl, fh, fs) } else { highpass(fl, fs) };
                Band { f, st: Default::default(), pow: [0.0; 3] }
            })
            .collect();
        let n = self.bands.len();
        self.level = vec![SILENT_DB; n];
        self.peak = vec![SILENT_DB; n];
        self.pan = vec![0.0; n];
        self.peak_age = vec![0.0; n];
        self.config = Some((sr, res));
        self.next = None;
    }

    /// Continue from `pos` with the filters as they are, not as a seek.
    pub fn rebase(&mut self, pos: f64) {
        if self.next.is_some() {
            self.next = Some(pos.floor() as i64);
        }
    }

    /// Process audio up to track frame `pos`; `dt` is the frame time (for
    /// peak hold).
    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, dt: f32, res: Resolution, response: Response) {
        let sr = track.rate();
        if self.config != Some((sr, res)) {
            self.build(sr, res);
        }
        let fs = sr as f64;
        let end = pos.floor() as i64;
        // A short step backwards (the record pulled back by hand): run the
        // filters over those frames in reverse, the order they were heard.
        let back = self.next.filter(|&n| end < n && (n - end) as f64 <= 0.25 * fs);
        let fresh = back.is_none() && self.next.is_none_or(|n| end < n || (end - n) as f64 > 0.25 * fs);
        let mut start = self.next.unwrap_or(end);
        // Frames before this one only settle the filters (after a seek).
        let mut measure_from = i64::MIN;
        if fresh {
            // Replay 4 time constants of audio before `end`, after a quarter
            // second for the filters to settle (the 20 Hz band rings longest).
            measure_from = end - (4.0 * response.tau() * fs) as i64;
            start = measure_from - (0.25 * fs) as i64;
            for b in &mut self.bands {
                b.st = Default::default();
                b.pow = [0.0; 3];
            }
            // Before the file starts there is genuinely silence.
            self.weight = if measure_from <= 0 { 1.0 } else { 0.0 };
            self.peak.fill(SILENT_DB);
        }
        let k = 1.0 - (-1.0 / (response.tau() * fs)).exp();
        let frames: Box<dyn Iterator<Item = i64>> = match back {
            Some(n) => Box::new((end..n).rev()),
            None => Box::new(start.max(0)..end),
        };
        for i in frames {
            let (l, r) = track.frame(i);
            let (l, r) = (l as f64, r as f64);
            let measure = i >= measure_from;
            for b in &mut self.bands {
                let yl = b.run(0, l);
                let yr = b.run(1, r);
                if measure {
                    let m = (yl + yr) * 0.5;
                    b.pow[0] += (yl * yl - b.pow[0]) * k;
                    b.pow[1] += (yr * yr - b.pow[1]) * k;
                    b.pow[2] += (m * m - b.pow[2]) * k;
                }
            }
            if measure {
                self.weight += (1.0 - self.weight) * k;
            }
        }
        self.next = Some(end);
        let norm = 1.0 / self.weight.max(1e-9);

        for (i, b) in self.bands.iter().enumerate() {
            // Mean square of a full-scale sine is 1/2: scale so it reads 0 dB.
            let p = b.pow[2] * norm;
            let db = if p > 1e-20 { (10.0 * (2.0 * p).log10()) as f32 } else { SILENT_DB };
            self.level[i] = db;
            let (pl, pr) = (b.pow[0], b.pow[1]);
            self.pan[i] = if pl + pr > 1e-20 { ((pr - pl) / (pr + pl)) as f32 } else { 0.0 };
            if db >= self.peak[i] {
                self.peak[i] = db;
                self.peak_age[i] = 0.0;
            } else {
                self.peak_age[i] += dt;
                if self.peak_age[i] > PEAK_HOLD_S {
                    self.peak[i] = (self.peak[i] - PEAK_FALL_DB_S * dt).max(db);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Track;
    use std::f64::consts::PI;

    fn tone(freq: f64, sr: u32, left: f32, right: f32) -> Track {
        let n = sr as usize * 2;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (2.0 * PI * freq * i as f64 / sr as f64).sin() as f32;
            samples.extend_from_slice(&[v * left, v * right]);
        }
        Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() }
    }

    fn levels(t: &Track, res: Resolution) -> (Vec<(f64, &'static str, bool)>, Rta) {
        let mut r = Rta::new();
        r.update(t, t.frames() as f64 - 1.0, 0.016, res, Response::Fast);
        (bands(res), r)
    }

    /// A full-scale sine at a band's midband reads 0 dB there; the adjacent
    /// third-octave bands read well below.
    #[test]
    fn calibrated_bands() {
        for (sr, f) in [(44100, 1000.0), (44100, 31.62), (48000, 10000.0)] {
            let t = tone(f, sr, 1.0, 1.0);
            let (b, r) = levels(&t, Resolution::Third);
            let i = b.iter().position(|x| (x.0 / f - 1.0).abs() < 0.01).unwrap();
            println!("{} Hz @ {sr}: {:.2} dB, neighbors {:.1} / {:.1}", f, r.level[i], r.level[i - 1], r.level[i + 1]);
            assert!(r.level[i].abs() < 0.15, "{}", r.level[i]);
            assert!(r.level[i - 1] < -15.0 && r.level[i + 1] < -15.0);
        }
        let t = tone(1000.0, 44100, 1.0, 1.0);
        let (b, r) = levels(&t, Resolution::Octave);
        let i = b.iter().position(|x| x.1 == "1k").unwrap();
        assert!(r.level[i].abs() < 0.15, "{}", r.level[i]);
    }

    /// The 20 kHz band at 44.1 kHz is a high-pass; a tone at its midband
    /// reads ~0 dB.
    #[test]
    fn top_band_highpass() {
        let t = tone(19953.0, 44100, 1.0, 1.0);
        let (_, r) = levels(&t, Resolution::Third);
        let top = *r.level.last().unwrap();
        println!("20k band, 20 kHz tone: {top:.2} dB");
        assert!(top.abs() < 0.15);
    }

    /// Hard-left tone: mid reads -6 dB, position -1.
    #[test]
    fn stereo_position() {
        let t = tone(1000.0, 48000, 1.0, 0.0);
        let (b, r) = levels(&t, Resolution::Third);
        let i = b.iter().position(|x| x.1 == "1k").unwrap();
        assert!((r.level[i] + 6.02).abs() < 0.15, "{}", r.level[i]);
        assert!((r.pan[i] + 1.0).abs() < 1e-3);
    }
}

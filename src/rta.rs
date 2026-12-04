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

/// One filter section as a topology-preserving state-variable filter
/// (Zavalishin's TPT SVF): a trapezoidal-integrator model of the analog
/// section, the same response as the bilinear-transformed biquad at a fixed
/// rate. Its state is the analog integrators' values, which stay meaningful
/// when the rate changes, so retuning as the record changes speed moves the
/// filter smoothly instead of ringing (a biquad's state belongs to its
/// coefficients and turns into a transient when they change).
#[derive(Clone, Copy)]
struct Section {
    kind: Kind,
    /// tan(w T / 2) of the section's pole, and its damping 2R (1/Q).
    g: f64,
    r2: f64,
    gain: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Second order: band-pass or high-pass output.
    Band,
    High,
    /// First-order high-pass.
    High1,
    /// Passes the signal through.
    Through,
    /// Outputs silence.
    Zero,
}

impl Section {
    const THROUGH: Self = Self { kind: Kind::Through, g: 0.0, r2: 0.0, gain: 1.0 };
    const ZERO: Self = Self { kind: Kind::Zero, g: 0.0, r2: 0.0, gain: 0.0 };

    /// A section with the analog pole `s` (rad/s, prewarped), at rate `fs`.
    fn pole(kind: Kind, s: Complex64, fs: f64) -> Self {
        let p = s / (2.0 * fs);
        let g = p.norm();
        Self { kind, g, r2: -2.0 * p.re / g, gain: 1.0 }
    }

    #[inline]
    fn run(&self, st: &mut [f64; 2], x: f64) -> f64 {
        match self.kind {
            Kind::Band | Kind::High => {
                let hp = (x - (self.r2 + self.g) * st[0] - st[1]) / (1.0 + self.g * (self.r2 + self.g));
                let v1 = self.g * hp;
                let bp = v1 + st[0];
                st[0] = bp + v1;
                let v2 = self.g * bp;
                st[1] = v2 + (v2 + st[1]);
                (if self.kind == Kind::Band { bp } else { hp }) * self.gain
            }
            Kind::High1 => {
                let v = (x - st[0]) * self.g / (1.0 + self.g);
                let lp = v + st[0];
                st[0] = lp + v;
                (x - lp) * self.gain
            }
            Kind::Through => x,
            Kind::Zero => 0.0,
        }
    }

    /// Magnitude response at digital frequency `w` (rad/sample).
    fn response(&self, w: f64) -> f64 {
        let s = Complex64::new(0.0, (w / 2.0).tan());
        let d = s * s + s * self.r2 * self.g + self.g * self.g;
        let h = match self.kind {
            Kind::Band => s * self.g / d,
            Kind::High => s * s / d,
            Kind::High1 => s / (s + self.g),
            Kind::Through => Complex64::new(1.0, 0.0),
            Kind::Zero => Complex64::new(0.0, 0.0),
        };
        h.norm() * self.gain
    }
}

fn prewarp(f: f64, fs: f64) -> f64 {
    2.0 * fs * (std::f64::consts::PI * f / fs).tan()
}

/// 3rd-order Butterworth prototype poles in the upper half plane (and -1).
fn prototype() -> [Complex64; 2] {
    [Complex64::from_polar(1.0, 2.0 * std::f64::consts::PI / 3.0), Complex64::new(-1.0, 0.0)]
}

/// 6th-order Butterworth band-pass [fl, fh], unity gain at the midband.
fn bandpass(fl: f64, fh: f64, fs: f64) -> [Section; 3] {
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
    let mut out = [s1, s2, s3].map(|s| Section::pole(Kind::Band, s, fs));
    let wc = 2.0 * (w0 / (2.0 * fs)).atan();
    let g: f64 = out.iter().map(|q| q.response(wc)).product();
    out[0].gain /= g;
    out
}

/// 6th-order Butterworth high-pass at fc, unity gain at Nyquist.
fn highpass(fc: f64, fs: f64) -> [Section; 3] {
    let wc = prewarp(fc, fs);
    let [pc, pr] = prototype();
    // Low-pass to high-pass: s -> wc / s, so each pole p becomes wc / p.
    // (Unity gain at Nyquist as they stand.)
    [Section::pole(Kind::High, wc / pc, fs), Section::pole(Kind::High1, wc / pr, fs), Section::THROUGH]
}

/// One band: its filter, and filter state for L and R.
struct Band {
    f: [Section; 3],
    st: [[[f64; 2]; 3]; 2],
    /// Time-weighted power of L, R and mid band signals.
    pow: [f64; 3],
}

impl Band {
    #[inline]
    fn run(&mut self, c: usize, x: f64) -> f64 {
        let mut v = x;
        for (q, st) in self.f.iter().zip(self.st[c].iter_mut()) {
            v = q.run(st, v);
        }
        v
    }
}

/// Frames between retunings while the speed changes within an update.
const SWEEP_STEP: i64 = 32;

pub struct Rta {
    config: Option<Resolution>,
    /// Rate the filters are tuned for (frames per heard second; see
    /// Audio::rate). A new rate retunes them in place, state kept, so the
    /// bands follow the record through speed changes without restarting.
    fs: f64,
    limit: f64,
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
            fs: 0.0,
            limit: f64::INFINITY,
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

    /// Band filters for `res` at rate `fs`, for audio with nothing above
    /// `limit` Hz (the playback filter's cutoff): a band reaching past it
    /// ends there.
    fn design(res: Resolution, fs: f64, limit: f64) -> Vec<[Section; 3]> {
        let half = match res {
            Resolution::Third => 10f64.powf(1.0 / 20.0),
            Resolution::Octave => 10f64.powf(3.0 / 20.0),
        };
        bands(res)
            .into_iter()
            .map(|(fm, _, _)| {
                let (fl, fh) = (fm / half, (fm * half).min(limit));
                if fl >= fh {
                    [Section::ZERO, Section::THROUGH, Section::THROUGH]
                } else if fh < 0.45 * fs {
                    bandpass(fl, fh, fs)
                } else if fl < 0.45 * fs {
                    highpass(fl, fs)
                } else {
                    // Above what's heard (the record turning slowly): silent.
                    [Section::ZERO, Section::THROUGH, Section::THROUGH]
                }
            })
            .collect()
    }

    /// Tune the filters for rate `fs` (and band limit), keeping their state.
    fn retune(&mut self, res: Resolution, fs: f64, limit: f64) {
        if fs != self.fs || limit != self.limit {
            for (b, f) in self.bands.iter_mut().zip(Self::design(res, fs, limit)) {
                b.f = f;
            }
            self.fs = fs;
            self.limit = limit;
        }
    }

    fn build(&mut self, fs: f64, res: Resolution) {
        self.bands = Self::design(res, fs, f64::INFINITY).into_iter().map(|f| Band { f, st: Default::default(), pow: [0.0; 3] }).collect();
        self.fs = fs;
        self.limit = f64::INFINITY;
        let n = self.bands.len();
        self.level = vec![SILENT_DB; n];
        self.peak = vec![SILENT_DB; n];
        self.pan = vec![0.0; n];
        self.peak_age = vec![0.0; n];
        self.config = Some(res);
        self.next = None;
    }

    /// Continue from `pos` with the filters as they are, not as a seek.
    /// Positions move by `d` frames (across a splice): carry on from there.
    pub fn shift(&mut self, d: f64) {
        if let Some(n) = &mut self.next {
            *n += d as i64;
        }
    }

    pub fn rebase(&mut self, pos: f64) {
        if self.next.is_some() {
            self.next = Some(pos.floor() as i64);
        }
    }

    /// Process audio up to track frame `pos`; `dt` is the frame time (for
    /// peak hold).
    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, dt: f32, res: Resolution, response: Response) {
        let fs = track.rate();
        let limit = track.limit();
        if self.config != Some(res) {
            self.build(fs, res);
        }
        // The rate the filters were last tuned for: within this update they
        // sweep from it to `fs` (see below).
        let fs0 = self.fs;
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
        let (frames, n): (Box<dyn Iterator<Item = i64>>, i64) = match back {
            Some(n) => (Box::new((end..n).rev()), n - end),
            None => (Box::new(start.max(0)..end), end - start.max(0)),
        };
        // The speed changed since the last update (a ramp, a hand): the
        // record went through the speeds between over these frames, so the
        // filters retune in steps of SWEEP_STEP frames along the way rather
        // than jumping at the end. A seek's replay is at the current speed.
        let sweep = !fresh && fs0 != fs && n > 0;
        if !sweep {
            self.retune(res, fs, limit);
        }
        let mut k = 1.0 - (-1.0 / (response.tau() * fs)).exp();
        for (j, i) in frames.enumerate() {
            if sweep && j as i64 % SWEEP_STEP == 0 {
                let f = fs0 + (fs - fs0) * ((j as i64 + SWEEP_STEP / 2).min(n) as f64 / n as f64);
                self.retune(res, f, limit);
                k = 1.0 - (-1.0 / (response.tau() * f)).exp();
            }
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
        self.retune(res, fs, limit);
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

    /// Varispeed: a 1000/1.08 Hz tone heard at 1.08x reads 0 dB in the 1 kHz
    /// band; and a speed change retunes the bands without restarting them.
    #[test]
    fn bars_hear_varispeed() {
        let sr = 48000u32;
        for s in [0.92, 1.08] {
            let t = tone(1000.0 / s, sr, 1.0, 1.0);
            let heard = crate::analysis::Heard { track: &t, end: i64::MAX, rate: sr as f64 * s, limit: f64::INFINITY, before: None, after: None };
            let mut r = Rta::new();
            r.update(&heard, t.frames() as f64 - 1.0, 0.016, Resolution::Third, Response::Fast);
            let i = bands(Resolution::Third).iter().position(|x| x.1 == "1k").unwrap();
            println!("speed {s}: 1k band {:.2} dB", r.level[i]);
            assert!(r.level[i].abs() < 0.15, "{}", r.level[i]);
        }
        // Retune mid-stream: the time weighting carries on.
        let t = tone(1000.0, sr, 1.0, 1.0);
        let mut r = Rta::new();
        r.update(&t, sr as f64, 0.016, Resolution::Third, Response::Fast);
        let w = r.weight;
        let heard = crate::analysis::Heard { track: &t, end: i64::MAX, rate: sr as f64 * 1.04, limit: f64::INFINITY, before: None, after: None };
        r.update(&heard, sr as f64 + 800.0, 0.016, Resolution::Third, Response::Fast);
        assert!(r.weight >= w, "time weighting restarted");
    }

    /// At a crawl the bands above the heard Nyquist frequency are silent
    /// (and every band's filter is still a stable one).
    #[test]
    fn bars_at_a_crawl() {
        let t = tone(10000.0, 48000, 1.0, 1.0);
        let heard = crate::analysis::Heard { track: &t, end: i64::MAX, rate: 48000.0 * 0.06, limit: f64::INFINITY, before: None, after: None };
        let mut r = Rta::new();
        r.update(&heard, t.frames() as f64 - 1.0, 0.016, Resolution::Third, Response::Fast);
        let b = bands(Resolution::Third);
        for (i, x) in b.iter().enumerate() {
            assert!(r.level[i].is_finite());
            if x.0 > 2000.0 {
                assert!(r.level[i] <= SILENT_DB, "{} band: {}", x.1, r.level[i]);
            }
        }
        let i = b.iter().position(|x| x.1 == "630").unwrap();
        assert!(r.level[i] > -6.0, "600 Hz heard: {}", r.level[i]);
    }
}

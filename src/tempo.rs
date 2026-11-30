//! Tempo analysis of a whole file.
//!
//! Three stages, all from textbook methods:
//!
//! 1. Onset envelope. Short-time spectra of the mid signal every ~5 ms;
//!    log-magnitude rises (spectral flux) summed in four bands (kick, body,
//!    mids, hats), each band normalized so a broken pattern in one band can't
//!    bury a steady pulse in another.
//! 2. Periodicity. The spectrum of the onset envelope over the whole file:
//!    a steady pulse at f Hz puts peaks at f, 2f, 3f, ... The strongest
//!    harmonic series picks the pulse; the other metrical levels (half,
//!    double, 3:2, ...) are measured from the same spectrum. The same
//!    measurement on short windows maps where the track has a pulse at all
//!    and what its local tempo is.
//! 3. Refinement. The pulse frequency is refined on the whole file with up
//!    to eight harmonics (the spectral peak of harmonic h is h times
//!    sharper), and separately on sections of the file; their spread gives
//!    the precision. Nothing is rounded to a "nice" value.
//!
//! The analysis doesn't decide which metrical level to call "the tempo";
//! that's a display convention applied to its measurements.

use crate::audio::Track;
use realfft::RealFftPlanner;
use realfft::num_complex::Complex;

/// Onset envelope rate target (Hz); the exact rate is sample_rate / hop.
const ENV_RATE: f64 = 200.0;
/// Onset bands (Hz).
const BANDS: [(f64, f64); 4] = [(30.0, 150.0), (150.0, 600.0), (600.0, 3000.0), (3000.0, 12000.0)];
/// Pulse search range.
pub const BPM_MIN: f64 = 40.0;
pub const BPM_MAX: f64 = 250.0;
/// Harmonics used to pick the pulse.
const PICK_HARMONICS: usize = 4;
/// Local windows: length and hop (s).
const LOCAL_LEN: f64 = 10.0;
const LOCAL_HOP: f64 = 2.5;
/// Display convention: the reading is the pulse moved by octaves into
/// [WINDOW_LO, WINDOW_HI) BPM, so dub reads 140 (not 70), DnB 172 (not 86),
/// house 124. (Hip-hop at 85-88 reads double; a trade made on purpose.)
pub const WINDOW_LO: f64 = 89.0;
pub const WINDOW_HI: f64 = 178.0;

pub struct Onsets {
    /// Envelope samples per second.
    pub rate: f64,
    pub env: Vec<f64>,
    /// The kick and body bands alone: where the beat lands (kick, snare),
    /// for the grid's phase. Off-beat hats would otherwise outvote them.
    pub low: Vec<f64>,
}

/// Stage 1: onset envelope.
pub fn onsets(track: &Track) -> Onsets {
    let sr = track.sample_rate as f64;
    let hop = (sr / ENV_RATE).round().max(1.0) as usize;
    let n = ((sr * 0.023) as usize).next_power_of_two().max(256);
    let win: Vec<f32> =
        (0..n).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()).collect();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let mut buf = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let bins = n / 2 + 1;
    let band_bins: Vec<(usize, usize)> = BANDS
        .iter()
        .map(|&(lo, hi)| {
            let a = ((lo * n as f64 / sr).ceil() as usize).max(1);
            let b = ((hi * n as f64 / sr).floor() as usize + 1).min(bins);
            (a, b.max(a))
        })
        .collect();

    let frames = track.frames();
    let count = frames / hop + 1;
    let mut prev = vec![0f32; bins];
    let mut cur = vec![0f32; bins];
    let mut flux = vec![vec![0f32; count]; BANDS.len()];
    // |X| of a full-scale sine is n/4 with a Hann window.
    let scale = 4.0 / n as f32;
    let s = &track.samples;
    for t in 0..count {
        let start = (t * hop) as i64 - (n / 2) as i64;
        if start >= 0 && start as usize + n <= frames {
            let base = start as usize * 2;
            for i in 0..n {
                buf[i] = (s[base + 2 * i] + s[base + 2 * i + 1]) * 0.5 * win[i];
            }
        } else {
            for i in 0..n {
                let (l, r) = track.frame(start + i as i64);
                buf[i] = (l + r) * 0.5 * win[i];
            }
        }
        fft.process_with_scratch(&mut buf, &mut spec, &mut scratch).expect("fft");
        for k in 0..bins {
            cur[k] = (1.0 + 1000.0 * spec[k].norm() * scale).ln();
        }
        if t > 0 {
            for (b, &(lo, hi)) in band_bins.iter().enumerate() {
                flux[b][t] = (lo..hi).map(|k| (cur[k] - prev[k]).max(0.0)).sum();
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }

    // Per band: keep what rises above the local mean (±0.5 s), then
    // normalize by RMS so each band contributes equally.
    let rate = sr / hop as f64;
    let half = (0.5 * rate) as usize;
    let mut env = vec![0f64; count];
    let mut low = vec![0f64; count];
    for (band, f) in flux.iter().enumerate() {
        let mut pre = vec![0f64; count + 1];
        for i in 0..count {
            pre[i + 1] = pre[i] + f[i] as f64;
        }
        let x: Vec<f64> = (0..count)
            .map(|i| {
                let (a, b) = (i.saturating_sub(half), (i + half + 1).min(count));
                (f[i] as f64 - (pre[b] - pre[a]) / (b - a) as f64).max(0.0)
            })
            .collect();
        let rms = (x.iter().map(|v| v * v).sum::<f64>() / count.max(1) as f64).sqrt();
        if rms > 1e-9 {
            env.iter_mut().zip(&x).for_each(|(e, v)| *e += v / rms);
            if band < 2 {
                low.iter_mut().zip(&x).for_each(|(e, v)| *e += v / rms);
            }
        }
    }
    Onsets { rate, env, low }
}

/// Whitened magnitude spectrum of the whole onset envelope: |O(f)| over its
/// mean within ±FLOOR_HZ (noise-like content sits near 1). Sharp peaks
/// need one beat grid that holds across the file.
struct Spectrum {
    df: f64,
    white: Vec<f64>,
}

const FLOOR_HZ: f64 = 0.5;

impl Spectrum {
    fn of(env: &[f64], rate: f64, f_max: f64) -> Self {
        let n = env.len();
        let m = n.next_power_of_two() * 4;
        let mean = env.iter().sum::<f64>() / n.max(1) as f64;
        let fft = RealFftPlanner::<f64>::new().plan_fft_forward(m);
        let mut buf = fft.make_input_vec();
        for (i, v) in env.iter().enumerate() {
            buf[i] = (v - mean) * (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos());
        }
        let mut out = fft.make_output_vec();
        fft.process(&mut buf, &mut out).expect("fft");
        let df = rate / m as f64;
        let kmax = ((f_max / df) as usize).min(out.len() - 1);
        let mag: Vec<f64> = out[..=kmax].iter().map(|c| c.norm()).collect();
        let mut pre = vec![0f64; mag.len() + 1];
        for i in 0..mag.len() {
            pre[i + 1] = pre[i] + mag[i];
        }
        let w = ((FLOOR_HZ / df) as usize).max(4);
        let white = (0..mag.len())
            .map(|i| {
                let (a, b) = (i.saturating_sub(w), (i + w + 1).min(mag.len()));
                let floor = (pre[b] - pre[a]) / (b - a) as f64;
                if floor > 0.0 { mag[i] / floor } else { 0.0 }
            })
            .collect();
        Self { df, white }
    }

    /// Largest whitened value within `tol` bins of `f`.
    fn peak(&self, f: f64, tol: usize) -> f64 {
        let k = (f / self.df).round() as usize;
        let (a, b) = (k.saturating_sub(tol), (k + tol + 1).min(self.white.len()));
        self.white[a.min(b)..b].iter().copied().fold(0.0, f64::max)
    }

    /// Harmonic score: mean whitened peak over the first harmonics of `f`.
    fn score(&self, f: f64) -> f64 {
        (1..=PICK_HARMONICS).map(|h| self.peak(h as f64 * f, h.max(2))).sum::<f64>() / PICK_HARMONICS as f64
    }
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 { 0.0 } else if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) }
}

/// Local clarity at or above which a window counts as having a pulse.
pub const LOCAL_PULSE: f64 = 6.0;
/// A window with a weaker pulse still counts toward coverage if one beat grid
/// holds across the whole file and the window's own tempo agrees with it
/// within LOCAL_AGREE: sparse beats (boom-bap) are steady but light on
/// onsets. Faint periodic textures in ambient music don't hold a grid.
pub const LOCAL_WEAK: f64 = 3.5;
pub const LOCAL_AGREE: f64 = 0.005;
/// Local tempo search range around the file's pulse (fraction).
const LOCAL_RANGE: f64 = 0.06;
/// Local scan step (fraction of the pulse).
const LOCAL_STEP: f64 = 0.001;
/// Local salience floor band (Hz).
const LOCAL_FLOOR: (f64, f64) = (0.5, 10.0);

/// Pulse in one short window: power spectrum of the envelope, normalized
/// by its median over the floor band, scored as a harmonic comb.
struct LocalScan {
    fft: std::sync::Arc<dyn realfft::RealToComplex<f64>>,
    m: usize,
    rate: f64,
    win: Vec<f64>,
    buf: Vec<f64>,
    out: Vec<Complex<f64>>,
    pow: Vec<f64>,
    floor: f64,
}

impl LocalScan {
    fn new(len: usize, rate: f64) -> Self {
        let m = (len * 4).next_power_of_two();
        let fft = RealFftPlanner::<f64>::new().plan_fft_forward(m);
        let win = (0..len).map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / len as f64).cos()).collect();
        let (buf, out) = (fft.make_input_vec(), fft.make_output_vec());
        Self { fft, m, rate, win, buf, out, pow: Vec::new(), floor: 1.0 }
    }

    /// Take the spectrum of one window.
    fn load(&mut self, env: &[f64]) {
        let mean = env.iter().sum::<f64>() / env.len() as f64;
        self.buf.fill(0.0);
        for (i, v) in env.iter().enumerate() {
            self.buf[i] = (v - mean) * self.win[i];
        }
        self.fft.process(&mut self.buf, &mut self.out).expect("fft");
        self.pow.clear();
        self.pow.extend(self.out.iter().map(|c| c.norm_sqr()));
        let df = self.rate / self.m as f64;
        let band = self.pow[(LOCAL_FLOOR.0 / df) as usize..(LOCAL_FLOOR.1 / df) as usize].to_vec();
        self.floor = median(&band).max(1e-30);
    }

    /// Normalized power at `x` Hz (interpolated between bins).
    fn at(&self, x: f64) -> f64 {
        let k = x / (self.rate / self.m as f64);
        let i = k.floor() as usize;
        if i + 1 >= self.pow.len() {
            return 0.0;
        }
        let t = k - i as f64;
        (self.pow[i] * (1.0 - t) + self.pow[i + 1] * t) / self.floor
    }

    /// (local pulse Hz, clarity) near `f` in the loaded window.
    fn pulse(&self, f: f64) -> (f64, f64) {
        let step = LOCAL_STEP * f;
        let steps = (2.0 * LOCAL_RANGE / LOCAL_STEP).round() as usize;
        let score = |fl: f64| (1..=PICK_HARMONICS).map(|h| self.at(h as f64 * fl)).sum::<f64>() / PICK_HARMONICS as f64;
        let vals: Vec<f64> = (0..=steps).map(|i| score(f * (1.0 - LOCAL_RANGE) + i as f64 * step)).collect();
        let k = (0..=steps).max_by(|&i, &j| vals[i].total_cmp(&vals[j])).unwrap();
        (f * (1.0 - LOCAL_RANGE) + k as f64 * step, vals[k])
    }
}

/// Sum over harmonics 1..=h of |O(k f)|² for a Hann-windowed stretch of the
/// envelope, by direct evaluation (any frequency, no bin grid).
fn harmonic_power(env: &[f64], rate: f64, f: f64, h: usize) -> f64 {
    let n = env.len();
    let mean = env.iter().sum::<f64>() / n.max(1) as f64;
    let wstep = Complex::from_polar(1.0, std::f64::consts::TAU / n as f64);
    let mut total = 0.0;
    for k in 1..=h {
        let step = Complex::from_polar(1.0, -std::f64::consts::TAU * k as f64 * f / rate);
        let mut ph = Complex::new(1.0, 0.0);
        let mut wph = Complex::new(1.0, 0.0);
        let mut acc = Complex::new(0.0, 0.0);
        for (i, v) in env.iter().enumerate() {
            // Hann = 0.5 - 0.5 cos(2π i / n) = 0.5 - 0.5 Re(wph).
            acc += ph * ((v - mean) * (0.5 - 0.5 * wph.re));
            ph *= step;
            wph *= wstep;
            if i & 1023 == 1023 {
                ph /= ph.norm();
                wph /= wph.norm();
            }
        }
        total += acc.norm_sqr();
    }
    total
}

/// Refine a pulse frequency known to within ±`hw` Hz on a stretch of the
/// envelope: maximize the harmonic power over a grid, first with four
/// harmonics, then eight over a narrower window. (The fundamental alone is
/// often weak in syncopated music, so it's never used by itself.) Returns Hz.
fn refine(env: &[f64], rate: f64, f0: f64, hw: f64) -> f64 {
    let mut lo = f0 - hw;
    let mut hi = f0 + hw;
    let mut best = f0;
    for &h in &[4usize, 8] {
        const STEPS: usize = 32;
        let step = (hi - lo) / STEPS as f64;
        let vals: Vec<f64> = (0..=STEPS).map(|i| harmonic_power(env, rate, lo + i as f64 * step, h)).collect();
        let k = (0..=STEPS).max_by(|&i, &j| vals[i].total_cmp(&vals[j])).unwrap();
        best = lo + k as f64 * step;
        if k > 0 && k < STEPS {
            let (y0, y1, y2) = (vals[k - 1], vals[k], vals[k + 1]);
            let d = y0 - 2.0 * y1 + y2;
            if d < 0.0 {
                best += (0.5 * (y0 - y2) / d).clamp(-0.5, 0.5) * step;
            }
        }
        lo = best - 2.0 * step;
        hi = best + 2.0 * step;
    }
    best
}

#[derive(Clone, Copy, Debug)]
pub struct Local {
    /// Window center (s).
    pub t: f64,
    pub bpm: f64,
    /// Whitened peak height at the pulse.
    pub clarity: f64,
}

#[derive(Clone, Debug)]
pub struct Analysis {
    /// The pulse (BPM): the strongest harmonic series, refined.
    pub bpm: f64,
    /// Standard error of `bpm` (BPM).
    pub se: f64,
    /// `bpm` comes from one beat grid that holds across the whole file
    /// (otherwise from the median of the local windows).
    pub coherent: bool,
    /// Fraction of local windows that have a pulse: a clear one, or a weaker
    /// one at the file's tempo.
    pub coverage: f64,
    /// Interquartile range of the local tempos (BPM).
    pub spread: f64,
    /// Harmonic score of the pick in the averaged window spectra (noise-like
    /// content sits near 1.4).
    pub clarity: f64,
    /// Refined BPM of each pulsed section of the file.
    pub sections: Vec<f64>,
    /// The strongest pulse related to `bpm` by 3:2 (a triplet or dotted
    /// feel), with its harmonic score relative to the pulse's.
    pub alt: Option<(f64, f64)>,
    pub local: Vec<Local>,
}

/// Robust standard error of the median-ish center of `v`, given `n_ind`
/// independent values.
fn robust_se(v: &[f64], n_ind: f64) -> f64 {
    let med = median(v);
    let mad = median(&v.iter().map(|b| (b - med).abs()).collect::<Vec<_>>());
    1.4826 * mad / n_ind.max(1.0).sqrt()
}

/// Stages 2 and 3. `None` for files too short to have a measurable pulse.
pub fn analyze(o: &Onsets) -> Option<Analysis> {
    let rate = o.rate;
    let env = &o.env;
    if (env.len() as f64) < 2.0 * LOCAL_LEN * rate {
        return None;
    }
    let f_lo = BPM_MIN / 60.0;
    let f_hi = BPM_MAX / 60.0;
    let wlen = (LOCAL_LEN * rate) as usize;
    let whop = (LOCAL_HOP * rate) as usize;
    let starts: Vec<usize> = (0..).map(|i| i * whop).take_while(|s| s + wlen <= env.len()).collect();
    let mut scan = LocalScan::new(wlen, rate);

    // Average of the windows' normalized spectra (Welch): blind to phase,
    // so edits and drift can't hide the pulse the way they can in a single
    // whole-file spectrum.
    let mut avg = vec![0f64; scan.m / 2 + 1];
    for &s in &starts {
        scan.load(&env[s..s + wlen]);
        avg.iter_mut().zip(&scan.pow).for_each(|(a, p)| *a += p / scan.floor);
    }
    avg.iter_mut().for_each(|a| *a /= starts.len() as f64);
    let df = rate / scan.m as f64;
    let at = |x: f64| {
        let k = x / df;
        let i = k.floor() as usize;
        if i + 1 >= avg.len() { 0.0 } else { avg[i] + (avg[i + 1] - avg[i]) * (k - i as f64) }
    };
    let score = |f: f64| (1..=PICK_HARMONICS).map(|h| at(h as f64 * f)).sum::<f64>() / PICK_HARMONICS as f64;

    // Pick: the frequency whose first harmonics are strongest together.
    let n_steps = ((f_hi / f_lo).ln() / LOCAL_STEP.ln_1p()) as i32;
    let f_pick = (0..=n_steps).map(|i| f_lo * (1.0 + LOCAL_STEP).powi(i)).max_by(|&a, &b| score(a).total_cmp(&score(b)))?;
    let clarity = score(f_pick);

    // Local map: scan each window near the pick, refine those with a pulse.
    let mut local = Vec::new();
    for &s in &starts {
        let w = &env[s..s + wlen];
        scan.load(w);
        let (mut fl, c) = scan.pulse(f_pick);
        if c >= LOCAL_PULSE {
            fl = refine(w, rate, fl, 2.0 * LOCAL_STEP * f_pick);
        }
        local.push(Local { t: (s + wlen / 2) as f64 / rate, bpm: fl * 60.0, clarity: c });
    }
    let pulsed: Vec<usize> = (0..local.len()).filter(|&i| local[i].clarity >= LOCAL_PULSE).collect();
    let pb: Vec<f64> = pulsed.iter().map(|&i| local[i].bpm).collect();
    let (f_loc, se_loc, spread) = if pb.len() >= 3 {
        let mut sorted = pb.clone();
        sorted.sort_by(f64::total_cmp);
        let q = |p: f64| sorted[((sorted.len() - 1) as f64 * p).round() as usize];
        let n_ind = pb.len() as f64 * LOCAL_HOP / LOCAL_LEN;
        (median(&pb) / 60.0, robust_se(&pb, n_ind), q(0.75) - q(0.25))
    } else {
        (refine(env, rate, f_pick, 1.0 / (env.len() as f64 / rate)), f64::INFINITY, f64::INFINITY)
    };

    // One grid over the whole file, checked against pulsed sections.
    let dur = env.len() as f64 / rate;
    let hw = (1.0 / dur).max(4.0 * se_loc.min(1.0) / 60.0);
    let f_all = refine(env, rate, f_loc, hw);
    let nsec = ((dur / 40.0) as usize).clamp(3, 8);
    let len = env.len() / nsec;
    let sec_pulsed = |a: usize, b: usize| {
        let (ta, tb) = (a as f64 / rate, b as f64 / rate);
        let w: Vec<&Local> = local.iter().filter(|l| l.t >= ta && l.t < tb).collect();
        !w.is_empty() && w.iter().filter(|l| l.clarity >= LOCAL_PULSE).count() * 2 >= w.len()
    };
    let sections: Vec<f64> = (0..nsec)
        .filter(|&i| sec_pulsed(i * len, (i + 1) * len))
        .map(|i| refine(&env[i * len..(i + 1) * len], rate, f_loc, hw.max(1.0 / (len as f64 / rate))) * 60.0)
        .collect();
    let se_sec = if sections.len() >= 2 { robust_se(&sections, sections.len() as f64) } else { f64::INFINITY };
    let coherent = sections.len() >= 2
        && (f_all * 60.0 - median(&sections)).abs() <= 3.0 * se_sec + 0.005
        && (f_all - f_loc).abs() * 60.0 <= 3.0 * se_loc + 0.01;
    let (f, se) = if coherent { (f_all, se_sec) } else { (f_loc, se_loc) };
    let agrees = |l: &Local| {
        l.clarity >= LOCAL_PULSE
            || (coherent && l.clarity >= LOCAL_WEAK && (l.bpm / (f * 60.0) - 1.0).abs() <= LOCAL_AGREE)
    };
    let coverage = local.iter().filter(|l| agrees(l)).count() as f64 / local.len().max(1) as f64;

    // 3:2 relatives (3·2ⁿ and 2ⁿ/3 times the pulse), scored in the
    // whole-file spectrum: a competing beat grid holds across the file; a
    // cross-rhythm in the stabs or hats doesn't.
    let spec = Spectrum::of(env, rate, f_hi * PICK_HARMONICS as f64 * 1.1);
    let base = spec.score(f).max(1e-9);
    let alt = (-4..=4)
        .flat_map(|n: i32| [3.0 * 2f64.powi(n), 2f64.powi(n) / 3.0])
        .map(|r| f * r)
        .filter(|&fc| fc >= f_lo && fc <= f_hi)
        .map(|fc| (fc * 60.0, spec.score(fc) / base))
        .max_by(|a, b| a.1.total_cmp(&b.1));

    Some(Analysis { bpm: f * 60.0, se, coherent, coverage, spread, clarity, sections, alt, local })
}

/// Stages 4 and 5: what the readout says.
#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    /// No pulse through enough of the file to name a tempo.
    None,
    /// One steady tempo, shown to `decimals` places; `alt` when a 3:2
    /// relative is about as strong.
    Steady { bpm: f64, decimals: usize, alt: Option<f64> },
    /// A pulse whose tempo moves around (played live, rubato, drifting).
    Varies { bpm: f64 },
}

/// Coverage below which there's no reading.
pub const MIN_COVERAGE: f64 = 0.5;
/// Local spread (IQR / tempo) above which the tempo "varies".
pub const MAX_SPREAD: f64 = 0.005;
/// A 3:2 relative at least this strong (harmonic score vs the pulse) is shown.
pub const ALT_SCORE: f64 = 0.85;

/// Move `bpm` by octaves into the display window.
pub fn fold(mut bpm: f64) -> f64 {
    while bpm < WINDOW_LO {
        bpm *= 2.0;
    }
    while bpm >= WINDOW_HI {
        bpm *= 0.5;
    }
    bpm
}

pub fn reading(a: &Analysis) -> Reading {
    if a.coverage < MIN_COVERAGE || !a.bpm.is_finite() {
        return Reading::None;
    }
    let bpm = fold(a.bpm);
    let k = bpm / a.bpm;
    let se = a.se * k;
    let steady = (a.coherent && se <= 0.02) || a.spread / a.bpm <= MAX_SPREAD;
    if !steady {
        return Reading::Varies { bpm };
    }
    let decimals = if se <= 0.005 {
        2
    } else if se <= 0.05 {
        1
    } else {
        0
    };
    let alt = a.alt.filter(|&(_, s)| s >= ALT_SCORE).map(|(b, _)| fold(b));
    Reading::Steady { bpm, decimals, alt }
}

impl Reading {
    /// Card text: "126.00 BPM", "139.99 / 93.33 BPM", "≈ 130 BPM · varies",
    /// "—".
    pub fn text(&self) -> String {
        match *self {
            Reading::None => "—".into(),
            Reading::Steady { bpm, decimals, alt: None } => format!("{bpm:.decimals$} BPM"),
            Reading::Steady { bpm, decimals, alt: Some(b) } => format!("{bpm:.decimals$} / {b:.decimals$} BPM"),
            Reading::Varies { bpm } => format!("≈ {bpm:.0} BPM · varies"),
        }
    }
}

/// The measured beat grid as a tempo map: beat count as a function of time,
/// piecewise linear through (time s, beat) knots and extended past the ends
/// at the first / last segment's tempo. Beats are at the displayed tempo
/// (the reading's octave), with integer counts on the beats.
#[derive(Clone, Debug)]
pub struct BeatMap {
    knots: Vec<(f64, f64)>,
    /// (window center s, focus 0..1): how clearly the local analysis hears
    /// a pulse that agrees with the map there. Linear between centers.
    focus: Vec<(f64, f32)>,
}

impl BeatMap {
    pub fn beat_at(&self, t: f64) -> f64 {
        let k = &self.knots;
        let i = k.partition_point(|&(kt, _)| kt <= t).clamp(1, k.len() - 1);
        let ((t0, b0), (t1, b1)) = (k[i - 1], k[i]);
        b0 + (t - t0) * (b1 - b0) / (t1 - t0)
    }

    /// Tempo of the map at `t` (beats per second).
    fn rate_at(&self, t: f64) -> f64 {
        let k = &self.knots;
        let i = k.partition_point(|&(kt, _)| kt <= t).clamp(1, k.len() - 1);
        (k[i].1 - k[i - 1].1) / (k[i].0 - k[i - 1].0)
    }

    /// How sure the analysis is of the beat at `t`: 1 where a window hears
    /// a clear pulse at the map's tempo, 0 where it hears none (or another).
    pub fn focus_at(&self, t: f64) -> f32 {
        let f = &self.focus;
        if f.is_empty() {
            return 1.0;
        }
        let i = f.partition_point(|&(ft, _)| ft <= t);
        if i == 0 {
            return f[0].1;
        }
        if i == f.len() {
            return f[i - 1].1;
        }
        let ((t0, a), (t1, b)) = (f[i - 1], f[i]);
        a + (b - a) * ((t - t0) / (t1 - t0)) as f32
    }

    /// Focus from each window's clarity (log scale, `FOCUS_CLARITY`) times
    /// its agreement with the map's local tempo (octave-free).
    fn with_focus(mut self, a: &Analysis, k: f64) -> Self {
        let (lo, hi) = (FOCUS_CLARITY.0.ln(), FOCUS_CLARITY.1.ln());
        self.focus = a
            .local
            .iter()
            .map(|l| {
                let c = ((l.clarity.max(1e-9).ln() - lo) / (hi - lo)).clamp(0.0, 1.0);
                let c = c * c * (3.0 - 2.0 * c);
                let dev = (l.bpm * k / (self.rate_at(l.t) * 60.0) - 1.0).abs();
                let agree = (1.0 - (dev - FOCUS_AGREE.0) / (FOCUS_AGREE.1 - FOCUS_AGREE.0)).clamp(0.0, 1.0);
                (l.t, (c * agree) as f32)
            })
            .collect();
        self
    }
}

/// Window clarity mapped to metronome focus: blurred at or below the first,
/// sharp at or above the second (log scale between).
const FOCUS_CLARITY: (f64, f64) = (3.0, 10.0);
/// Relative tempo disagreement with the map: full focus within the first,
/// none past the second.
const FOCUS_AGREE: (f64, f64) = (0.005, 0.015);

/// Where the beats of a grid with `period` (s) fall in a stretch of the
/// envelope starting at `offset` s: the envelope folded at the period, its
/// peak bin refined. Returns the time of a beat, in [0, period).
fn grid_phase(env: &[f64], rate: f64, period: f64, offset: f64) -> f64 {
    const BINS: usize = 96;
    let (mut sum, mut cnt) = ([0f64; BINS], [0f64; BINS]);
    for (i, v) in env.iter().enumerate() {
        let t = offset + i as f64 / rate;
        let b = (((t / period).rem_euclid(1.0)) * BINS as f64) as usize % BINS;
        sum[b] += v;
        cnt[b] += 1.0;
    }
    let prof: Vec<f64> = (0..BINS).map(|b| if cnt[b] > 0.0 { sum[b] / cnt[b] } else { 0.0 }).collect();
    let sm: Vec<f64> =
        (0..BINS).map(|b| prof[(b + BINS - 1) % BINS] + 2.0 * prof[b] + prof[(b + 1) % BINS]).collect();
    let k = (0..BINS).max_by(|&a, &b| sm[a].total_cmp(&sm[b])).unwrap();
    let (y0, y1, y2) = (sm[(k + BINS - 1) % BINS], sm[k], sm[(k + 1) % BINS]);
    let d = y0 - 2.0 * y1 + y2;
    let off = if d < 0.0 { (0.5 * (y0 - y2) / d).clamp(-0.5, 0.5) } else { 0.0 };
    // Bin centers; flux marks a rise between frames, half a hop early.
    (((k as f64 + 0.5 + off) / BINS as f64) * period + 0.5 / rate).rem_euclid(period)
}

/// The beat grid behind a reading, for the metronome. One grid across the
/// file when it holds; otherwise linked from each pulsed window's own tempo
/// and phase, so it follows a drifting band. None when there's no reading.
pub fn beat_map(o: &Onsets, a: &Analysis, r: &Reading) -> Option<BeatMap> {
    let bpm = match *r {
        Reading::None => return None,
        Reading::Steady { bpm, .. } | Reading::Varies { bpm } => bpm,
    };
    let k = bpm / a.bpm; // octave from the pulse to the display
    // One grid only when the reading itself is steady: when it varies, a
    // fixed grid would drift off the band by up to half a beat.
    if a.coherent && matches!(r, Reading::Steady { .. }) {
        let period = 60.0 / bpm;
        let t0 = grid_phase(&o.low, o.rate, period, 0.0);
        return Some(BeatMap { knots: vec![(t0, 0.0), (t0 + period, 1.0)], focus: vec![] }.with_focus(a, k));
    }
    let wlen = (LOCAL_LEN * o.rate) as usize;
    let mut knots: Vec<(f64, f64)> = Vec::new();
    let mut prev_period = 0.0;
    for l in a.local.iter().filter(|l| l.clarity >= LOCAL_PULSE) {
        let period = 60.0 / (l.bpm * k);
        let s = ((l.t * o.rate) as usize).saturating_sub(wlen / 2);
        let e = (s + wlen).min(o.env.len());
        let ph = grid_phase(&o.low[s..e], o.rate, period, s as f64 / o.rate);
        // The beat nearest the window's center.
        let b = ph + ((l.t - ph) / period).round() * period;
        match knots.last() {
            None => knots.push((b, 0.0)),
            Some(&(tb, kb)) => {
                let n = ((b - tb) / (0.5 * (period + prev_period))).round();
                if n >= 1.0 {
                    knots.push((b, kb + n));
                }
            }
        }
        prev_period = period;
    }
    let knots = match knots.len() {
        0 => return None,
        1 => vec![knots[0], (knots[0].0 + prev_period, knots[0].1 + 1.0)],
        _ => knots,
    };
    Some(BeatMap { knots, focus: vec![] }.with_focus(a, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kick-like thump (decaying 55 Hz sine) on every beat, plus a hat
    /// (decaying noise) on the off-beats, optionally swung.
    fn beat_track(bpm: impl Fn(f64) -> f64, secs: f64, sr: u32, swing: f64) -> Track {
        let n = (secs * sr as f64) as usize;
        let mut samples = vec![0f32; n * 2];
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        let mut t = 0.0;
        while t < secs {
            let period = 60.0 / bpm(t);
            let i0 = (t * sr as f64) as usize;
            for j in 0..(0.25 * sr as f64) as usize {
                let i = i0 + j;
                if i >= n {
                    break;
                }
                let x = j as f64 / sr as f64;
                let v = (0.8 * (std::f64::consts::TAU * 55.0 * x).sin() * (-x * 18.0).exp()) as f32;
                samples[2 * i] += v;
                samples[2 * i + 1] += v;
            }
            let h0 = ((t + period * (0.5 + swing)) * sr as f64) as usize;
            for j in 0..(0.04 * sr as f64) as usize {
                let i = h0 + j;
                if i >= n {
                    break;
                }
                let v = 0.2 * noise() * (-(j as f32) / sr as f32 * 120.0).exp();
                samples[2 * i] += v;
                samples[2 * i + 1] += v;
            }
            t += period;
        }
        Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() }
    }

    fn run(t: &Track) -> Analysis {
        analyze(&onsets(t)).expect("analysis")
    }

    /// The pulse at the octave nearest `bpm`.
    fn octave_near(a: &Analysis, bpm: f64) -> f64 {
        let r = (bpm / a.bpm).log2().round();
        a.bpm * 2f64.powf(r)
    }

    #[test]
    fn steady_tempo_is_precise() {
        for (bpm, sr) in [(124.0, 44100), (122.6, 48000), (174.0, 44100)] {
            let a = run(&beat_track(|_| bpm, 180.0, sr, 0.0));
            assert!((octave_near(&a, bpm) - bpm).abs() < 0.01, "{bpm}: {a:?}");
            assert!(a.se < 0.01, "{bpm}: se {}", a.se);
            assert_eq!(reading(&a), Reading::Steady { bpm: octave_near(&a, bpm), decimals: 2, alt: None });
            assert!(a.clarity > 3.0, "{bpm}: clarity {}", a.clarity);
        }
    }

    /// A steady tempo whose grid jumps by 0.37 beat every 20 s (edits,
    /// dropped beats): no single grid fits the file, the local map still does.
    #[test]
    fn phase_jumps_keep_the_tempo() {
        let base = beat_track(|_| 130.0, 120.0, 44100, 0.0);
        let sr = 44100usize;
        let seg = 20 * sr;
        let shift = (60.0 / 130.0 * 0.37 * sr as f64) as usize;
        let mut samples = Vec::new();
        for (k, chunk) in base.samples.chunks(seg * 2).enumerate() {
            let skip = (k * shift * 2) % (seg * 2);
            samples.extend_from_slice(&chunk[skip.min(chunk.len())..]);
            samples.extend_from_slice(&chunk[..skip.min(chunk.len())]);
        }
        let t = Track { name: "j".into(), sample_rate: 44100, samples, info: Default::default() };
        let a = run(&t);
        assert!((octave_near(&a, 130.0) - 130.0).abs() < 0.02, "{} ±{} coherent {}", a.bpm, a.se, a.coherent);
    }

    /// The beat map puts beats on the kicks (within 10 ms).
    #[test]
    fn beat_map_is_on_the_kicks() {
        let t = beat_track(|_| 124.0, 120.0, 44100, 0.0);
        let o = onsets(&t);
        let a = analyze(&o).unwrap();
        let r = reading(&a);
        let m = beat_map(&o, &a, &r).expect("beat map");
        let period = 60.0 / 124.0;
        for k in [10.0, 100.0, 200.0] {
            let kick = k * period;
            let b = m.beat_at(kick);
            let err = (b - b.round()) * period;
            assert!(err.abs() < 0.010, "beat {k}: {:.1} ms off", err * 1000.0);
        }
    }

    /// Audit (prints): how far the beat map's beats land from the kicks,
    /// across tempos, start offsets, a drifting tempo, swing, both rates.
    #[test]
    #[ignore]
    fn audit_beat_phase() {
        for (name, sr, swing, offset, bpm) in [
            ("95 bpm", 44100, 0.0, 0.37, Box::new(|_: f64| 95.0) as Box<dyn Fn(f64) -> f64>),
            ("124", 44100, 0.0, 0.37, Box::new(|_| 124.0)),
            ("140 (48k)", 48000, 0.0, 0.11, Box::new(|_| 140.0)),
            ("140 (44.1k)", 44100, 0.0, 0.11, Box::new(|_| 140.0)),
            ("140 (48k) off .37", 48000, 0.0, 0.37, Box::new(|_| 140.0)),
            ("124 (48k)", 48000, 0.0, 0.37, Box::new(|_| 124.0)),
            ("140 off .37", 44100, 0.0, 0.37, Box::new(|_| 140.0)),
            ("172", 44100, 0.0, 0.29, Box::new(|_| 172.0)),
            ("128 swung", 44100, 0.12, 0.2, Box::new(|_| 128.0)),
            ("drift 120->126", 44100, 0.0, 0.25, Box::new(|t| 120.0 + 6.0 * t / 150.0)),
        ] {
            // Shift the track so its first kick is `offset` s in.
            let raw = beat_track(&bpm, 150.0, sr, swing);
            let pad = (offset * sr as f64) as usize * 2;
            let mut samples = vec![0f32; pad];
            samples.extend_from_slice(&raw.samples);
            let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
            let o = onsets(&t);
            let a = analyze(&o).unwrap();
            let r = reading(&a);
            let m = beat_map(&o, &a, &r).expect("beat map");
            // Kick times, as beat_track lays them down (then shifted).
            let (mut k, mut errs) = (0.0, Vec::new());
            while k < 148.0 {
                let period = 60.0 / bpm(k);
                let kick = k + offset;
                if kick > 15.0 {
                    let b = m.beat_at(kick);
                    errs.push((b - b.round()) * 60.0 / bpm(k) * 1000.0);
                }
                k += period;
            }
            let mean = errs.iter().sum::<f64>() / errs.len() as f64;
            let worst = errs.iter().fold(0.0f64, |w, e| if e.abs() > w.abs() { *e } else { w });
            let fixed = m.knots.len() == 2;
            println!("{name:<17} {:<20} {} grid  beat offset: mean {mean:+5.1} ms, worst {worst:+5.1} ms",
                r.text(), if fixed { "fixed   " } else { "windowed" });
        }
    }

    /// A band that speeds up (120 to 126 BPM over 2.5 min) reads "varies",
    /// and the metronome follows it: within 10 ms of every kick (a single
    /// grid at the average tempo drifted half a beat off).
    #[test]
    fn beat_map_follows_a_drifting_band() {
        let bpm = |t: f64| 120.0 + 6.0 * t / 150.0;
        let t = beat_track(bpm, 150.0, 44100, 0.0);
        let o = onsets(&t);
        let a = analyze(&o).unwrap();
        let r = reading(&a);
        assert!(matches!(r, Reading::Varies { .. }), "{}", r.text());
        let m = beat_map(&o, &a, &r).expect("beat map");
        let mut k = 0.0;
        while k < 145.0 {
            let period = 60.0 / bpm(k);
            if k > 15.0 {
                let b = m.beat_at(k);
                let err = (b - b.round()) * period;
                assert!(err.abs() < 0.010, "at {k:.1} s: {:.1} ms off", err * 1000.0);
            }
            k += period;
        }
    }

    /// An ambient intro (noise, no pulse) before the beat comes in: the
    /// metronome's focus is low there and full once the kicks start.
    #[test]
    fn focus_follows_the_pulse() {
        let sr = 44100;
        let mut t = beat_track(|_| 124.0, 150.0, sr, 0.0);
        let mut seed = 7u32;
        for v in &mut t.samples[..(40 * sr as usize) * 2] {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * 0.1;
        }
        let o = onsets(&t);
        let a = analyze(&o).unwrap();
        let m = beat_map(&o, &a, &reading(&a)).expect("beat map");
        assert!(m.focus_at(15.0) < 0.2, "intro focus {}", m.focus_at(15.0));
        assert!(m.focus_at(100.0) > 0.9, "groove focus {}", m.focus_at(100.0));
    }

    #[test]
    fn swing_keeps_the_beat() {
        let a = run(&beat_track(|_| 128.0, 120.0, 44100, 0.12));
        assert!((octave_near(&a, 128.0) - 128.0).abs() < 0.01, "{a:?}");
    }

    #[test]
    fn noise_has_no_clear_pulse() {
        let sr = 44100;
        let n = 120 * sr as usize;
        let mut seed = 99u32;
        let samples: Vec<f32> = (0..n * 2)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * 0.3
            })
            .collect();
        let t = Track { name: "n".into(), sample_rate: sr, samples, info: Default::default() };
        let a = run(&t);
        assert!(a.clarity < 3.0, "clarity {}", a.clarity);
        assert_eq!(reading(&a), Reading::None);
    }

    #[test]
    fn drift_shows_in_the_local_map() {
        // 90 → 100 BPM over three minutes.
        let a = run(&beat_track(|t| 90.0 + 10.0 * t / 180.0, 180.0, 44100, 0.0));
        let (first, last) = (a.local.first().unwrap().bpm, a.local.last().unwrap().bpm);
        let r = last / first;
        assert!(r > 1.08 && r < 1.13, "{first} → {last}");
        assert!(matches!(reading(&a), Reading::Varies { .. }), "{:?}", reading(&a));
    }
}

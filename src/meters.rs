//! Level and loudness metering.
//!
//! Loudness follows ITU-R BS.1770-4 / EBU R128: K-weighting, momentary
//! (400 ms) and short-term (3 s) windows, gated integrated loudness, and
//! loudness range (EBU Tech 3342). Peaks are true peaks: 4x oversampled so
//! peaks between samples (what a DAC actually reconstructs) are caught.
//!
//! Whole-file values (integrated, LRA, true-peak max) are computed once when
//! a track loads; they describe the file. Momentary and short-term are live:
//! the audio K-weighted as it's heard, at the speed it's heard at, so they
//! describe what the speakers get (at 1x they agree with the file figures).

use std::collections::VecDeque;
use std::f64::consts::PI;

use crate::analysis::{Audio, Frames};
use crate::audio::Track;

/// Block size for stored K-weighted energies (10 ms resolution).
pub const BLOCK_SECS: f64 = 0.010;
/// Absolute gate for integrated loudness and LRA.
const ABS_GATE_LUFS: f64 = -70.0;

fn lufs(mean_square_sum: f64) -> f64 {
    -0.691 + 10.0 * mean_square_sum.max(1e-20).log10()
}

pub fn db(x: f64) -> f64 {
    20.0 * x.max(1e-20).log10()
}

/// BS.1770 K-weighting: a high shelf (head effects) then a high-pass
/// (RLB curve). Coefficients derived for any sample rate the way libebur128
/// does; at 48 kHz they equal the standard's published values.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn k_shelf(sr: f64) -> Self {
        let f0 = 1681.974450955533;
        let g = 3.999843853973347;
        let q = 0.7071752369554196;
        let k = (PI * f0 / sr).tan();
        let vh = 10f64.powf(g / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        Self {
            b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        }
    }

    fn k_highpass(sr: f64) -> Self {
        let f0 = 38.13547087602444;
        let q = 0.5003270373238773;
        let k = (PI * f0 / sr).tan();
        let a0 = 1.0 + k / q + k * k;
        Self { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0] }
    }
}

/// K-weighting for the live meters: the same two filters as state-variable
/// sections (TPT SVF), which give the biquads' exact response at a fixed
/// rate but keep meaningful state when retuned as the record changes speed
/// (see rta::Section). Output: c_hp hp + c_bp bp + c_lp lp.
#[derive(Clone, Copy)]
struct KSvf {
    g: f64,
    r2: f64,
    c: [f64; 3],
}

impl KSvf {
    /// Biquad::k_shelf as an SVF: H = vh hp + vb (1/Q) bp + lp.
    fn shelf(sr: f64) -> Self {
        let (f0, gain_db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
        let g = (PI * f0 / sr.max(2.0 * f0 / 0.9)).tan();
        if f0 >= 0.45 * sr {
            // Heard so slowly that the whole band lies below the shelf: flat
            // (hp + 2R bp + lp is the input exactly).
            return Self { g, r2: 1.0 / q, c: [1.0, 1.0 / q, 1.0] };
        }
        let vh = 10f64.powf(gain_db / 20.0);
        let vb = vh.powf(0.4996667741545416);
        Self { g, r2: 1.0 / q, c: [vh, vb / q, 1.0] }
    }

    /// Biquad::k_highpass as an SVF (with its HF gain, 1 + k/Q + k^2).
    fn highpass(sr: f64) -> Self {
        let (f0, q) = (38.13547087602444, 0.5003270373238773);
        let g = (PI * f0 / sr).tan();
        Self { g, r2: 1.0 / q, c: [1.0 + g / q + g * g, 0.0, 0.0] }
    }

    #[inline]
    fn run(&self, st: &mut [f64; 2], x: f64) -> f64 {
        let hp = (x - (self.r2 + self.g) * st[0] - st[1]) / (1.0 + self.g * (self.r2 + self.g));
        let v1 = self.g * hp;
        let bp = v1 + st[0];
        st[0] = bp + v1;
        let v2 = self.g * bp;
        let lp = v2 + st[1];
        st[1] = lp + v2;
        self.c[0] * hp + self.c[1] * bp + self.c[2] * lp
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    z1: f64,
    z2: f64,
}

impl State {
    fn run(&mut self, f: &Biquad, x: f64) -> f64 {
        let y = f.b[0] * x + self.z1;
        self.z1 = f.b[1] * x - f.a[0] * y + self.z2;
        self.z2 = f.b[2] * x - f.a[1] * y;
        y
    }
}

/// True-peak interpolator: windowed-sinc 4x oversampling (phases 1/4, 2/4, 3/4).
struct TruePeak {
    phases: [[f64; TP_TAPS]; 3],
}

const TP_HALF: usize = 16;
const TP_TAPS: usize = TP_HALF * 2;

impl TruePeak {
    fn new() -> Self {
        let mut phases = [[0.0; TP_TAPS]; 3];
        for (p, ph) in phases.iter_mut().enumerate() {
            let frac = (p + 1) as f64 / 4.0;
            let mut sum = 0.0;
            for (j, c) in ph.iter_mut().enumerate() {
                // Tap j sits at offset (j - HALF + 1) from the left sample.
                let x = frac - (j as f64 - TP_HALF as f64 + 1.0);
                let sinc = if x.abs() < 1e-12 { 1.0 } else { (PI * x).sin() / (PI * x) };
                let w = x / (TP_HALF as f64 + 1.0);
                let blackman = 0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos();
                *c = sinc * blackman;
                sum += *c;
            }
            ph.iter_mut().for_each(|c| *c /= sum);
        }
        Self { phases }
    }

    /// Largest |value| at and between frames `i` and `i + 1` of one channel.
    fn around<S: Frames + ?Sized>(&self, src: &S, ch: usize, i: i64) -> f64 {
        let get = |k: i64| {
            let (l, r) = src.frame(k);
            (if ch == 0 { l } else { r }) as f64
        };
        let mut m = get(i).abs();
        for ph in &self.phases {
            let mut acc = 0.0;
            for (j, c) in ph.iter().enumerate() {
                acc += c * get(i + j as i64 - TP_HALF as i64 + 1);
            }
            m = m.max(acc.abs());
        }
        m
    }
}

/// Whole-file loudness figures, the overview's envelopes and the whole-file
/// histograms. The loader sends it in stages as they're done (envelope,
/// then bands, then histograms: see `complete`).
#[derive(Clone)]
pub struct FileLoudness {
    block_len: usize,
    pub integrated: Option<f64>,
    /// BS.1770 gating blocks (mean K-weighted energy of each 400 ms window,
    /// 100 ms apart), so a tape's tracks can be gated together (album
    /// loudness; see tape_loudness).
    pub gate_blocks: Vec<f64>,
    pub lra: Option<f64>,
    /// Max true peak of the file (dBTP).
    pub true_peak_db: f64,
    /// Raw (unweighted) amplitude envelope per 10 ms block, for the overview
    /// waveform: sample peak over both channels, and mean square per channel.
    env_peak: Vec<f32>,
    env_ms: Vec<[f32; 2]>,
    /// Whole-file sample histograms (linear, log); filled in by the loader.
    pub hist: Option<[crate::hist::Histogram; 2]>,
    /// Per 10 ms block: mean square of the low, mid and high bands (both
    /// channels averaged), for the band overview; filled in by the loader.
    bands: Vec<[f32; 3]>,
    /// The waveform overview's blocks, a quarter of `block_len` (2.5 ms),
    /// filled in with the bands: per channel, the sample peak and the RMS;
    /// then each band's RMS (both channels); all as amplitudes (0-1 of full
    /// scale) in 16 bits (WAVE_ONE).
    wave_len: usize,
    wave: Vec<[u16; 7]>,
}

/// Full scale in a waveform block's 16 bits (a step is -96 dB).
pub const WAVE_ONE: f32 = 65535.0;

impl FileLoudness {
    /// The heap memory this analysis holds (bytes, by allocation).
    pub fn heap_bytes(&self) -> u64 {
        let v = |n: usize, size: usize| (n * size) as u64;
        v(self.gate_blocks.capacity(), 8)
            + v(self.env_peak.capacity(), 4)
            + v(self.env_ms.capacity(), 8)
            + v(self.bands.capacity(), 12)
            + v(self.wave.capacity(), 14)
            + self.hist.as_ref().map_or(0, |h| h.iter().map(|h| h.counts.iter().map(|c| v(c.capacity(), 8)).sum::<u64>()).sum())
    }
}

/// Band overview scale: levels from BAND_FLOOR_DB to 0 dBFS RMS.
pub const BAND_FLOOR_DB: f32 = -36.0;

impl FileLoudness {
    pub fn analyze(track: &Track) -> Self {
        let sr = track.sample_rate as f64;
        let block_len = ((sr * BLOCK_SECS).round() as usize).max(1);
        let (shelf, hp) = (Biquad::k_shelf(sr), Biquad::k_highpass(sr));
        let mut st = [[State::default(); 2]; 2];
        let frames = track.frames();
        let mut energy = Vec::with_capacity(frames / block_len + 1);
        let mut acc = 0.0f64;
        let mut n = 0usize;
        let mut sample_peak = 0.0f64;
        let mut env_peak = Vec::with_capacity(energy.capacity());
        let mut env_ms = Vec::with_capacity(energy.capacity());
        let (mut bpk, mut bms) = (0.0f64, [0.0f64; 2]);
        for i in 0..frames {
            let (l, r) = track.frame(i as i64);
            for (c, x) in [l as f64, r as f64].into_iter().enumerate() {
                sample_peak = sample_peak.max(x.abs());
                bpk = bpk.max(x.abs());
                bms[c] += x * x;
                let s = st[c][0].run(&shelf, x);
                let y = st[c][1].run(&hp, s);
                acc += y * y;
            }
            n += 1;
            if n == block_len || i + 1 == frames {
                energy.push((acc / n as f64) as f32);
                env_peak.push(bpk as f32);
                env_ms.push([(bms[0] / n as f64) as f32, (bms[1] / n as f64) as f32]);
                acc = 0.0;
                n = 0;
                bpk = 0.0;
                bms = [0.0; 2];
            }
        }

        // True peak: intersample peaks only occur near loud samples, so
        // oversample around samples within 4 dB of the sample peak.
        let tp = TruePeak::new();
        let threshold = sample_peak * 10f64.powf(-4.0 / 20.0);
        let mut true_peak = sample_peak;
        for i in 0..frames as i64 {
            let (l, r) = track.frame(i);
            for (c, x) in [l, r].into_iter().enumerate() {
                if (x as f64).abs() >= threshold {
                    true_peak = true_peak.max(tp.around(track, c, i)).max(tp.around(track, c, i - 1));
                }
            }
        }

        let blocks_per = |secs: f64| ((secs / BLOCK_SECS).round() as usize).max(1);
        let gate_blocks = window_energies(&energy, blocks_per(0.4), blocks_per(0.1));
        let integrated = gated_mean(&gate_blocks, -10.0);
        let lra = loudness_range(&window_energies(&energy, blocks_per(3.0), blocks_per(0.1)));
        Self { block_len, integrated, gate_blocks, lra, true_peak_db: db(true_peak), env_peak, env_ms, hist: None, bands: Vec::new(), wave_len: (block_len / 4).max(1), wave: Vec::new() }
    }

    /// Split the file into the three crossover bands (in padded chunks, so
    /// the zero-phase filters never hold the whole file) and store each
    /// band's mean square per block.
    /// They fill in from the file's start, a chunk at a time; `progress`
    /// sees the analysis after each chunk (what's done so far), so it can
    /// be shown as it comes.
    pub fn compute_bands(&mut self, track: &Track, xo: crate::analysis::Crossover, mut progress: impl FnMut(&FileLoudness)) {
        let frames = track.frames() as i64;
        let bl = self.block_len as i64;
        let chunk = bl * 1000; // 10 s
        let pad = (track.sample_rate as i64 / 2).max(1);
        self.bands = Vec::with_capacity(self.env_ms.len());
        let wl = self.wave_len as i64;
        self.wave = Vec::with_capacity((frames / wl + 1) as usize);
        let mut acc = WaveAcc::default();
        let mut a = 0;
        while a < frames {
            let b = (a + chunk).min(frames);
            let bands = crate::analysis::split_bands(track, a - pad, b + pad, xo);
            // The waveform's blocks, sample by sample (their edges needn't
            // meet the chunks').
            for i in a..b {
                let (l, r) = track.frame(i);
                let j = (i - (a - pad)) as usize;
                acc.add(l, r, [bands[0].data[j], bands[1].data[j], bands[2].data[j]]);
                if (i + 1) % wl == 0 || i + 1 == frames {
                    self.wave.push(acc.take());
                }
            }
            let mut s = a;
            while s < b {
                let e = (s + bl).min(b);
                let mut ms = [0f32; 3];
                for (k, band) in bands.iter().enumerate() {
                    let sum: f64 = (s..e)
                        .map(|i| {
                            let [l, r] = band.data[(i - (a - pad)) as usize];
                            (l as f64 * l as f64 + r as f64 * r as f64) * 0.5
                        })
                        .sum();
                    ms[k] = (sum / (e - s) as f64) as f32;
                }
                self.bands.push(ms);
                s = e;
            }
            a = b;
            progress(self);
        }
    }

    /// Every stage is in (the histograms come last).
    pub fn complete(&self) -> bool {
        self.hist.is_some()
    }

    pub fn has_bands(&self) -> bool {
        !self.bands.is_empty()
    }
}

/// A waveform block being gathered.
#[derive(Default)]
struct WaveAcc {
    n: u32,
    peak: [f32; 2],
    sq: [f64; 2],
    band: [f64; 3],
}

impl WaveAcc {
    fn add(&mut self, l: f32, r: f32, bands: [[f32; 2]; 3]) {
        self.n += 1;
        self.peak = [self.peak[0].max(l.abs()), self.peak[1].max(r.abs())];
        self.sq[0] += l as f64 * l as f64;
        self.sq[1] += r as f64 * r as f64;
        for (k, [bl, br]) in bands.into_iter().enumerate() {
            self.band[k] += (bl as f64 * bl as f64 + br as f64 * br as f64) * 0.5;
        }
    }

    /// The block, as stored; and a fresh start.
    fn take(&mut self) -> [u16; 7] {
        let n = self.n.max(1) as f64;
        let q = |a: f64| (a.min(1.0) * WAVE_ONE as f64).round() as u16;
        let out = [
            q(self.peak[0] as f64),
            q(self.peak[1] as f64),
            q((self.sq[0] / n).sqrt()),
            q((self.sq[1] / n).sqrt()),
            q((self.band[0] / n).sqrt()),
            q((self.band[1] / n).sqrt()),
            q((self.band[2] / n).sqrt()),
        ];
        *self = Self::default();
        out
    }
}

/// One file's place on a tape, for the overview: where it starts, in its
/// own sample frames from the tape's time origin (negative before it).
pub struct Spliced<'a> {
    pub start: i64,
    pub rate: u32,
    pub file: &'a FileLoudness,
}

/// Overview columns over a tape of spliced files: `n` columns from column
/// `first`, where `per_span` columns cover `span_s` seconds and column 0
/// starts at the tape's time origin. A column spanning a splice takes in
/// both sides' blocks (that's what the tape holds there). Dots (`bands`
/// false): (RMS, peak, stereo position, has audio); bands: (low, mid, high,
/// has audio), a file without its band split counting as no audio.
///
/// Block edges in exact integer arithmetic: a column's edges must not
/// depend on where the strip has scrolled to, or float rounding moves an
/// edge across a block boundary from one frame to the next and the column
/// flickers (a loud neighbouring block in, then out).
pub fn tape_columns(files: &[Spliced], span_s: u32, per_span: usize, first: i64, n: usize, bands: bool, out: &mut Vec<[f32; 4]>) {
    out.clear();
    let level = |ms: f32| ((10.0 * ms.max(1e-12).log10() - BAND_FLOOR_DB) / -BAND_FLOOR_DB).clamp(0.0, 1.0);
    // Blocks [a, b) of `f` in column k.
    let blocks = |f: &Spliced, k: i64, len: usize| {
        let bl = f.file.block_len as i128;
        let edge = |k: i64| {
            (k as i128 * span_s as i128 * f.rate as i128 - per_span as i128 * f.start as i128).div_euclid(per_span as i128 * bl) as i64
        };
        let (a, b) = (edge(k), edge(k + 1));
        let b = b.max(a + 1);
        let (a, b) = (a.max(0), b.min(len as i64));
        (b > a).then_some((a as usize, b as usize))
    };
    for c in 0..n {
        let k = first + c as i64;
        let mut any = false;
        let (mut pk, mut ml, mut mr, mut count) = (0.0f32, 0.0f64, 0.0f64, 0usize);
        let mut m = [0f32; 3];
        for f in files {
            let len = if bands { f.file.bands.len() } else { f.file.env_peak.len() };
            let Some((a, b)) = blocks(f, k, len) else { continue };
            any = true;
            if bands {
                for v in &f.file.bands[a..b] {
                    for j in 0..3 {
                        m[j] = m[j].max(v[j]);
                    }
                }
            } else {
                pk = f.file.env_peak[a..b].iter().copied().fold(pk, f32::max);
                for e in &f.file.env_ms[a..b] {
                    ml += e[0] as f64;
                    mr += e[1] as f64;
                }
                count += b - a;
            }
        }
        if !any {
            out.push([0.0; 4]);
        } else if bands {
            out.push([level(m[0]), level(m[1]), level(m[2]), 1.0]);
        } else {
            let rms = ((ml + mr) / (2.0 * count as f64)).sqrt() as f32;
            let pan = if ml + mr > 1e-20 { ((mr - ml) / (mr + ml)) as f32 } else { 0.0 };
            out.push([rms, pk, pan, 1.0]);
        }
    }
}

/// The waveform overview's columns over a tape of spliced files, as
/// tape_columns places them (`n` from column `first`, `per_span` to
/// `span_s` seconds; integer edges, so a column never changes as it
/// scrolls), two vec4s each: (left peak, right peak, left RMS, right RMS),
/// then (low, mid, high RMS, has audio); amplitudes, 0-1 of full scale.
/// Peaks are the most in the column, RMS over all of it (a column taking
/// in a splice takes both sides). A column narrower than a block takes the
/// one block its start is in.
pub fn wave_columns(files: &[Spliced], span_s: u32, per_span: usize, first: i64, n: usize, out: &mut Vec<[f32; 4]>) {
    out.clear();
    for c in 0..n {
        let k = first + c as i64;
        let mut any = false;
        let mut pk = [0u16; 2];
        let mut sq = [0f64; 5];
        let mut count = 0usize;
        for f in files {
            let wl = f.file.wave_len as i128;
            let len = f.file.wave.len() as i64;
            let edge = |k: i64| (k as i128 * span_s as i128 * f.rate as i128 - per_span as i128 * f.start as i128).div_euclid(per_span as i128 * wl) as i64;
            let (a, b) = (edge(k), edge(k + 1));
            let (a, b) = (a.max(0), b.max(a + 1).min(len));
            if b <= a {
                continue;
            }
            any = true;
            for w in &f.file.wave[a as usize..b as usize] {
                pk = [pk[0].max(w[0]), pk[1].max(w[1])];
                for j in 0..5 {
                    let v = w[2 + j] as f64;
                    sq[j] += v * v;
                }
            }
            count += (b - a) as usize;
        }
        if !any {
            out.push([0.0; 4]);
            out.push([0.0; 4]);
            continue;
        }
        let rms = |j: usize| ((sq[j] / count as f64).sqrt() / WAVE_ONE as f64) as f32;
        out.push([pk[0] as f32 / WAVE_ONE, pk[1] as f32 / WAVE_ONE, rms(0), rms(1)]);
        out.push([rms(2), rms(3), rms(4), 1.0]);
    }
}

/// A tape's loudness, as one programme (BS.1770 album loudness): its
/// tracks' gating blocks gated together, and its loudest true peak.
/// `tracks`: (gating blocks, true peak dBTP) per track. None if it's silent.
pub fn tape_loudness(tracks: &[(Vec<f64>, f64)]) -> Option<(f64, f64)> {
    let all: Vec<f64> = tracks.iter().flat_map(|(b, _)| b.iter().copied()).collect();
    let integrated = gated_mean(&all, -10.0)?;
    let peak = tracks.iter().map(|t| t.1).fold(f64::NEG_INFINITY, f64::max);
    Some((integrated, peak))
}

/// Energies of `len`-block windows stepped by `hop` blocks.
fn window_energies(energy: &[f32], len: usize, hop: usize) -> Vec<f64> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + len <= energy.len() {
        out.push(energy[i..i + len].iter().map(|&e| e as f64).sum::<f64>() / len as f64);
        i += hop;
    }
    out
}

/// BS.1770 gated integrated loudness: absolute gate, then a relative gate
/// `rel` LU below the mean of what passed.
fn gated_mean(blocks: &[f64], rel: f64) -> Option<f64> {
    let abs: Vec<f64> = blocks.iter().copied().filter(|&e| lufs(e) > ABS_GATE_LUFS).collect();
    if abs.is_empty() {
        return None;
    }
    let gate = lufs(abs.iter().sum::<f64>() / abs.len() as f64) + rel;
    let kept: Vec<f64> = abs.into_iter().filter(|&e| lufs(e) > gate).collect();
    (!kept.is_empty()).then(|| lufs(kept.iter().sum::<f64>() / kept.len() as f64))
}

/// EBU Tech 3342 loudness range: spread (10th to 95th percentile) of gated
/// short-term loudness.
fn loudness_range(short_term: &[f64]) -> Option<f64> {
    let abs: Vec<f64> = short_term.iter().copied().filter(|&e| lufs(e) > ABS_GATE_LUFS).collect();
    if abs.is_empty() {
        return None;
    }
    let gate = lufs(abs.iter().sum::<f64>() / abs.len() as f64) - 20.0;
    let mut kept: Vec<f64> = abs.into_iter().map(lufs).filter(|&l| l > gate).collect();
    if kept.is_empty() {
        return None;
    }
    kept.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| kept[((kept.len() - 1) as f64 * p).round() as usize];
    Some(pct(0.95) - pct(0.10))
}

/// Momentary (400 ms) and short-term (3 s) loudness of what's heard: the
/// audio K-weighted live with the filters tuned for the rate it's heard at
/// (see analysis::Audio::rate), fed in the order it's heard (backwards when
/// the record goes backwards), averaged over windows of heard time. After a
/// seek, the 3 s before it are replayed.
struct Live {
    fs: f64,
    shelf: KSvf,
    hp: KSvf,
    /// Per channel: shelf and high-pass state.
    st: [[[f64; 2]; 2]; 2],
    /// Next track frame to process.
    next: Option<i64>,
    /// Heard history, newest last, in blocks of about LIVE_BLOCK_S: (sum
    /// over frames of K-weighted energy (both channels) x heard seconds per
    /// frame, heard seconds). `acc` is the block being filled.
    blocks: VecDeque<(f64, f64)>,
    acc: (f64, f64),
}

const LIVE_BLOCK_S: f64 = 0.010;
const SHORT_TERM_S: f64 = 3.0;
/// Replayed before a seek's 3 s so the K-weighting filters have settled.
const LIVE_SETTLE_S: f64 = 0.1;

impl Live {
    fn new() -> Self {
        Self {
            fs: 0.0,
            shelf: KSvf::shelf(48000.0),
            hp: KSvf::highpass(48000.0),
            st: Default::default(),
            next: None,
            blocks: VecDeque::new(),
            acc: (0.0, 0.0),
        }
    }

    fn feed(&mut self, l: f32, r: f32) {
        let mut e = 0.0;
        for (c, x) in [l as f64, r as f64].into_iter().enumerate() {
            let s = self.shelf.run(&mut self.st[c][0], x);
            let y = self.hp.run(&mut self.st[c][1], s);
            e += y * y;
        }
        let w = 1.0 / self.fs;
        self.acc.0 += e * w;
        self.acc.1 += w;
        if self.acc.1 >= LIVE_BLOCK_S {
            self.blocks.push_back(self.acc);
            self.acc = (0.0, 0.0);
            // Keep a little over 3 s heard.
            let mut t: f64 = self.blocks.iter().map(|b| b.1).sum();
            while t - self.blocks[0].1 >= SHORT_TERM_S {
                t -= self.blocks.pop_front().unwrap().1;
            }
        }
    }

    /// Tune the K-weighting for rate `fs`, keeping its state.
    fn retune(&mut self, fs: f64) {
        if fs != self.fs {
            self.shelf = KSvf::shelf(fs);
            self.hp = KSvf::highpass(fs);
            self.fs = fs;
        }
    }

    /// Process the audio heard up to track frame `pos`.
    fn update<A: Audio + ?Sized>(&mut self, src: &A, pos: f64) {
        let fs = src.rate();
        let fs0 = if self.fs > 0.0 { self.fs } else { fs };
        let end = pos.floor() as i64;
        let near = |n: i64| ((n - end).abs() as f64) <= 0.25 * fs;
        let (frames, n, fresh): (Box<dyn Iterator<Item = i64>>, i64, bool) = match self.next {
            // The record went backwards: heard in reverse.
            Some(n) if end < n && near(n) => (Box::new((end..n).rev()), n - end, false),
            Some(n) if end >= n && near(n) => (Box::new(n..end), end - n, false),
            _ => {
                // A seek (or the first update): replay the last 3 s.
                self.st = Default::default();
                self.blocks.clear();
                self.acc = (0.0, 0.0);
                let start = end - ((SHORT_TERM_S + LIVE_SETTLE_S) * fs).ceil() as i64;
                (Box::new(start..end), end - start, true)
            }
        };
        // A speed change since the last update: retune along the way, as the
        // bars do (rta::SWEEP_STEP).
        let sweep = !fresh && fs0 != fs && n > 0;
        if !sweep {
            self.retune(fs);
        }
        for (j, i) in frames.enumerate() {
            if sweep && j as i64 % 32 == 0 {
                self.retune(fs0 + (fs - fs0) * ((j as i64 + 16).min(n) as f64 / n as f64));
            }
            let (l, r) = src.frame(i);
            self.feed(l, r);
        }
        self.retune(fs);
        self.next = Some(end);
    }

    /// Mean K-weighted energy over the last `secs` heard (time not yet
    /// heard counts as silence, as in a meter's sliding window).
    fn window(&self, secs: f64) -> f64 {
        let (mut e, mut t) = self.acc;
        for b in self.blocks.iter().rev() {
            if t >= secs {
                break;
            }
            let f = ((secs - t) / b.1).min(1.0);
            e += b.0 * f;
            t += b.1 * f;
        }
        e / secs
    }
}

/// Live meter state with standard ballistics.
pub struct Meters {
    tp: TruePeak,
    /// Per channel, dBFS: peak bar (instant attack, IEC fall), peak hold,
    /// RMS (300 ms window).
    pub peak: [f64; 2],
    pub hold: [f64; 2],
    hold_age: [f32; 2],
    pub rms: [f64; 2],
    /// Seconds left on each channel's over (> 0 dBTP) indicator.
    pub over: [f32; 2],
    pub momentary: Option<f64>,
    pub short_term: Option<f64>,
    /// Highest momentary loudness heard since the track loaded (or last
    /// seek), whatever speed it was heard at.
    pub momentary_max: Option<f64>,
    last_pos: f64,
    live: Live,
}

pub const FLOOR_DB: f64 = -120.0;
/// IEC 60268-18 style fall: 20 dB in 1.7 s.
const FALL_DB_PER_S: f64 = 20.0 / 1.7;
const HOLD_SECS: f32 = 2.0;
const OVER_SECS: f32 = 3.0;

impl Meters {
    pub fn new() -> Self {
        Self {
            tp: TruePeak::new(),
            peak: [FLOOR_DB; 2],
            hold: [FLOOR_DB; 2],
            hold_age: [0.0; 2],
            rms: [FLOOR_DB; 2],
            over: [0.0; 2],
            momentary: None,
            short_term: None,
            momentary_max: None,
            last_pos: 0.0,
            live: Live::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self { tp: TruePeak::new(), ..Self::new() };
    }

    /// Continue from `pos` without treating the step as a seek.
    /// Positions move by `d` frames (the same place on the tape, counted
    /// in the next track's frames across a splice): carry on from there.
    pub fn shift(&mut self, d: f64) {
        self.last_pos += d;
        if let Some(n) = &mut self.live.next {
            *n += d as i64;
        }
    }

    pub fn rebase(&mut self, pos: f64) {
        self.last_pos = pos;
        // Loudness carries on from the silence just heard, not a replay.
        if self.live.next.is_some() {
            self.live.next = Some(pos.floor() as i64);
        }
    }

    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, dt: f32) {
        let sr = track.rate();
        let delta = pos - self.last_pos;
        // (Small steps back are the record moving backwards, not a seek.)
        let jumped = delta.abs() > 0.25 * sr;
        if jumped {
            self.momentary_max = None;
        }
        let start = if jumped { pos - sr / 60.0 } else { self.last_pos };
        self.last_pos = pos;

        // True peak of the audio played since the last frame.
        let mut new_peak = [0.0f64; 2];
        if delta != 0.0 {
            let (a, b) = (start.min(pos).floor() as i64, start.max(pos).floor() as i64);
            for i in a..b.max(a + 1) {
                for (c, p) in new_peak.iter_mut().enumerate() {
                    *p = p.max(self.tp.around(track, c, i));
                }
            }
        }
        // RMS over the last 300 ms.
        let n = (sr * 0.3) as i64;
        let end = pos.floor() as i64;
        let mut ms = [0.0f64; 2];
        for i in end - n..end {
            let (l, r) = track.frame(i);
            ms[0] += (l as f64).powi(2);
            ms[1] += (r as f64).powi(2);
        }
        for c in 0..2 {
            let pk = db(new_peak[c]);
            self.peak[c] = if pk >= self.peak[c] { pk } else { (self.peak[c] - FALL_DB_PER_S * dt as f64).max(pk) };
            if delta == 0.0 {
                self.peak[c] = self.peak[c].max(FLOOR_DB);
            }
            if self.peak[c] >= self.hold[c] {
                self.hold[c] = self.peak[c];
                self.hold_age[c] = 0.0;
            } else {
                self.hold_age[c] += dt;
                if self.hold_age[c] > HOLD_SECS {
                    self.hold[c] = (self.hold[c] - FALL_DB_PER_S * dt as f64).max(self.peak[c]);
                }
            }
            self.rms[c] = db((ms[c] / n as f64).sqrt());
            self.over[c] = if pk > 0.0 { OVER_SECS } else { (self.over[c] - dt).max(0.0) };
        }

        self.live.update(track, pos);
        self.momentary = Some(lufs(self.live.window(0.4))).filter(|&l| l > ABS_GATE_LUFS);
        self.short_term = Some(lufs(self.live.window(SHORT_TERM_S))).filter(|&l| l > ABS_GATE_LUFS);
        if let Some(m) = self.momentary {
            self.momentary_max = Some(self.momentary_max.map_or(m, |x| x.max(m)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xo() -> crate::analysis::Crossover {
        crate::analysis::Crossover { low_hz: 246.0, high_hz: 2484.0 }
    }

    fn waved(t: &Track) -> FileLoudness {
        let mut f = FileLoudness::analyze(t);
        f.compute_bands(t, xo(), |_| {});
        f
    }

    /// A one-sample click on the right channel: one column holds it, at its
    /// exact height, on the right only; the columns either side are silent.
    #[test]
    fn a_click_is_one_column_at_its_height() {
        let sr = 48000;
        let mut t = tone(1.0, 0.0, sr, 4.0, true);
        let at = 2 * sr as usize + 123;
        t.samples[at * 2 + 1] = -0.5;
        let f = waved(&t);
        // 4000 columns to 4 s: 1 ms each, finer than a block (2.5 ms), so
        // the click's block shows in the columns starting in it.
        let files = [Spliced { start: 0, rate: sr, file: &f }];
        let mut out = Vec::new();
        wave_columns(&files, 4, 4000, 0, 4000, &mut out);
        let lit: Vec<usize> = (0..4000).filter(|&c| out[2 * c][1] > 0.0).collect();
        assert!(!lit.is_empty() && lit.len() <= 3, "{lit:?}");
        let block = at / f.wave_len;
        for &c in &lit {
            assert_eq!(c * 48 / f.wave_len, block, "column {c} outside the click's block");
            assert!((out[2 * c][1] - 0.5).abs() < 1e-4, "peak {}", out[2 * c][1]);
            assert_eq!(out[2 * c][0], 0.0, "left is silent");
        }
        // Coarser (60 s across 3580 columns, as on screen): exactly one.
        wave_columns(&files, 60, 3580, 0, 240, &mut out);
        let lit: Vec<usize> = (0..240).filter(|&c| out[2 * c][1] > 0.0).collect();
        assert_eq!(lit.len(), 1, "{lit:?}");
        assert!((out[2 * lit[0]][1] - 0.5).abs() < 1e-4);
    }

    /// A full-scale sine's body is its RMS (0.707), its edge its peak (1),
    /// both channels; at 50 Hz it's all low band, at 8 kHz all high. (Sample
    /// peaks: 7919 Hz, not 8000, whose six samples a cycle never land on
    /// the crest and truly peak at 0.866.)
    #[test]
    fn a_sine_measures_true() {
        let sr = 48000;
        for (freq, band) in [(50.0, 0), (1000.0, 1), (7919.0, 2)] {
            let t = tone(freq, 1.0, sr, 4.0, true);
            let f = waved(&t);
            let files = [Spliced { start: 0, rate: sr, file: &f }];
            let mut out = Vec::new();
            // Columns of 100 ms, in the middle (clear of the filters' ends).
            wave_columns(&files, 4, 40, 10, 20, &mut out);
            for c in 0..20 {
                let (a, b) = (out[2 * c], out[2 * c + 1]);
                assert!(a[0] > 0.99 && a[1] > 0.99, "{freq} Hz peak {a:?}");
                assert!((a[2] - 0.7071).abs() < 0.005 && (a[3] - 0.7071).abs() < 0.005, "{freq} Hz rms {a:?}");
                let share = b[band] / (b[0] + b[1] + b[2]);
                assert!(share > 0.9, "{freq} Hz: band {band} share {share:.3} ({b:?})");
            }
        }
    }

    /// A column's value is the tape under it, wherever the strip has
    /// scrolled to: asking from another first column gives the same column.
    #[test]
    fn wave_columns_hold_still_as_they_scroll() {
        let sr = 44100;
        let t = tone(97.0, 0.8, sr, 6.0, true);
        let f = waved(&t);
        let files = [Spliced { start: 1234, rate: sr, file: &f }];
        let (mut a, mut b) = (Vec::new(), Vec::new());
        wave_columns(&files, 60, 3583, 100, 200, &mut a);
        wave_columns(&files, 60, 3583, 137, 200, &mut b);
        assert_eq!(&a[2 * 37..], &b[..2 * 163]);
    }

    fn tone(freq: f64, amp: f64, sr: u32, secs: f64, stereo: bool) -> Track {
        let n = (sr as f64 * secs) as usize;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (amp * (2.0 * PI * freq * i as f64 / sr as f64).sin()) as f32;
            samples.extend_from_slice(&[v, if stereo { v } else { 0.0 }]);
        }
        Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() }
    }

    /// Two tracks spliced on a tape draw exactly the columns of one file
    /// that is the two joined: the overview runs on across the splice. (A
    /// first track of whole 10 ms blocks, so the joined file's blocks are
    /// the two tracks' blocks.) And the columns don't depend on where the
    /// strip has scrolled to.
    #[test]
    fn tape_columns_run_on_across_a_splice() {
        let sr = 44100;
        let a = tone(220.0, 0.5, sr, 7.37, true);
        let a = Track { samples: a.samples[..(a.frames() / 441 * 441) * 2].to_vec(), ..a };
        let b = tone(1000.0, 0.2, sr, 9.1, false);
        let joined = Track { samples: [a.samples.clone(), b.samples.clone()].concat(), ..tone(1.0, 0.0, sr, 0.0, true) };
        let (la, lb, lj) = (FileLoudness::analyze(&a), FileLoudness::analyze(&b), FileLoudness::analyze(&joined));
        let start_b = a.frames() as i64;
        let tape = [Spliced { start: 0, rate: sr, file: &la }, Spliced { start: start_b, rate: sr, file: &lb }];
        let one = [Spliced { start: 0, rate: sr, file: &lj }];
        let (mut t, mut j) = (Vec::new(), Vec::new());
        // 30 s over 101 columns: 0.297 s each, so a column spans the splice.
        tape_columns(&tape, 30, 101, -10, 80, false, &mut t);
        tape_columns(&one, 30, 101, -10, 80, false, &mut j);
        assert_eq!(t, j);
        // Scrolled on by 7 columns: the same columns, moved.
        let mut t2 = Vec::new();
        tape_columns(&tape, 30, 101, -3, 73, false, &mut t2);
        assert_eq!(t2[..], t[7..]);
        // Before the tape starts and after it ends: empty.
        assert_eq!(t[0], [0.0; 4]);
        let mut end = Vec::new();
        tape_columns(&tape, 30, 101, 60, 5, false, &mut end);
        assert!(end.iter().all(|c| c[3] == 0.0));
    }

    /// Tracks at different rates splice in time, not frames: a 48 kHz
    /// track after a 44.1 kHz one starts where the first ends.
    #[test]
    fn tape_columns_splice_mixed_rates() {
        let a = tone(220.0, 0.5, 44100, 3.0, true);
        let b = tone(220.0, 0.5, 48000, 3.0, true);
        let (la, lb) = (FileLoudness::analyze(&a), FileLoudness::analyze(&b));
        // b starts at 3.0 s, in its own frames.
        let tape = [Spliced { start: 0, rate: 44100, file: &la }, Spliced { start: 144000, rate: 48000, file: &lb }];
        let mut t = Vec::new();
        // 1 s columns from 0: six of tone, then nothing.
        tape_columns(&tape, 10, 10, 0, 8, false, &mut t);
        assert!(t[..6].iter().all(|c| c[3] == 1.0 && (c[0] - 0.5 / 2f32.sqrt()).abs() < 0.01), "{t:?}");
        assert!(t[6..].iter().all(|c| c[3] == 0.0));
    }

    #[test]
    fn k_weighting_matches_bs1770_at_48k() {
        let s = Biquad::k_shelf(48000.0);
        let h = Biquad::k_highpass(48000.0);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-8;
        assert!(close(s.b[0], 1.53512485958697) && close(s.b[1], -2.69169618940638));
        assert!(close(s.b[2], 1.19839281085285) && close(s.a[0], -1.69065929318241));
        assert!(close(s.a[1], 0.73248077421585));
        assert!(close(h.a[0], -1.99004745483398) && close(h.a[1], 0.99007225036621));
    }

    /// Run the live meters over `t` heard at `rate` (the file's rate times
    /// the speed) from `from` to `to` seconds of track time, at 60 fps.
    fn listen(t: &Track, rate: f64, end: i64, from: f64, to: f64) -> Meters {
        let heard = crate::analysis::Heard { track: t, end, rate, limit: f64::INFINITY, before: None, after: None };
        let sr = t.sample_rate as f64;
        let mut m = Meters::new();
        let mut pos = from * sr;
        while pos < to * sr {
            pos = (pos + rate / 60.0).min(to * sr);
            m.update(&heard, pos, 1.0 / 60.0);
        }
        m
    }

    /// EBU Tech 3341 case 1: stereo 1 kHz sine at -23 dBFS reads -23.0 LUFS
    /// momentary, short-term and integrated, with LRA 0.
    #[test]
    fn ebu_minus_23() {
        for sr in [44100, 48000] {
            let amp = 10f64.powf(-23.0 / 20.0);
            let t = tone(1000.0, amp, sr, 20.0, true);
            let f = FileLoudness::analyze(&t);
            let i = f.integrated.unwrap();
            let m = listen(&t, sr as f64, i64::MAX, 6.0, 10.0);
            let (mo, st) = (m.momentary.unwrap(), m.short_term.unwrap());
            println!("{sr} Hz: I {i:.2}, M {mo:.2}, S {st:.2}, LRA {:.2}", f.lra.unwrap());
            assert!((i + 23.0).abs() < 0.1, "integrated {i}");
            assert!((mo + 23.0).abs() < 0.1 && (st + 23.0).abs() < 0.1);
            assert!(f.lra.unwrap() < 0.1);
        }
    }

    /// Paused at 10 s: the meters hear silence from there. Momentary
    /// (400 ms) has fallen ~3 dB by 200 ms and is gone by 450 ms; short-term
    /// (3 s) is still reading then; the peak bar falls rather than dropping.
    #[test]
    fn pause_winds_down() {
        let sr = 48000;
        let amp = 10f64.powf(-23.0 / 20.0);
        let t = tone(1000.0, amp, sr, 20.0, true);
        let p = 10.0 * sr as f64;
        let m = |s: f64| listen(&t, sr as f64, p as i64, 6.0, 10.0 + s);
        let m02 = m(0.2).momentary.unwrap();
        assert!((m02 + 26.0).abs() < 0.2, "momentary after 200 ms: {m02}");
        let m45 = m(0.45);
        assert!(m45.momentary.is_none());
        assert!(m45.short_term.is_some_and(|l| l > -25.0));

        let heard = crate::analysis::Heard { track: &t, end: p as i64, rate: sr as f64, limit: f64::INFINITY, before: None, after: None };
        let mut mt = Meters::new();
        let mut pos = p - 0.1 * sr as f64;
        let mut peaks = Vec::new();
        for _ in 0..60 {
            pos += sr as f64 / 60.0;
            mt.update(&heard, pos, 1.0 / 60.0);
            peaks.push(mt.peak[0]);
        }
        // Full level just before the pause, then a steady fall, not a drop.
        assert!((peaks[4] + 23.0).abs() < 0.5, "{:?}", &peaks[..8]);
        assert!(peaks[10] > -30.0 && peaks[10] < peaks[4], "{:?}", &peaks[..12]);
        assert!(mt.momentary.is_none());
    }

    /// At 1x the live meters agree with the file's own 10 ms block analysis
    /// (the integrated figure's basis): music-like noise whose level moves,
    /// momentary and short-term within 0.05 dB.
    #[test]
    fn live_agrees_with_file_blocks() {
        let sr = 48000u32;
        let n = 12 * sr as usize;
        let mut x = 0x1234_5678u64;
        let samples: Vec<f32> = (0..n)
            .flat_map(|i| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let w = ((x >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.5;
                let env = 0.6 + 0.4 * (2.0 * PI * 0.7 * i as f64 / sr as f64).sin();
                let v = (w * env) as f32;
                [v, v * 0.8]
            })
            .collect();
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        // Reference: K-weighted energy per 10 ms block, as FileLoudness does.
        let (shelf, hp) = (Biquad::k_shelf(sr as f64), Biquad::k_highpass(sr as f64));
        let mut st = [[State::default(); 2]; 2];
        let mut blocks = Vec::new();
        let (mut acc, bl) = (0.0, (sr as usize) / 100);
        for i in 0..n {
            let (l, r) = t.frame(i as i64);
            for (c, v) in [l as f64, r as f64].into_iter().enumerate() {
                let s = st[c][0].run(&shelf, v);
                let y = st[c][1].run(&hp, s);
                acc += y * y;
            }
            if (i + 1) % bl == 0 {
                blocks.push(acc / bl as f64);
                acc = 0.0;
            }
        }
        let at = 10.0;
        let k = (at * 100.0) as usize;
        let file = |secs: f64| {
            let nb = (secs * 100.0) as usize;
            lufs(blocks[k - nb..k].iter().sum::<f64>() / nb as f64)
        };
        let m = listen(&t, sr as f64, i64::MAX, 5.0, at);
        let (dm, ds) = (m.momentary.unwrap() - file(0.4), m.short_term.unwrap() - file(3.0));
        println!("live - file: momentary {dm:+.4} dB, short-term {ds:+.4} dB");
        assert!(dm.abs() < 0.05 && ds.abs() < 0.05);
    }

    /// Varispeed: a 30 Hz tone heard at 0.92x is a 27.6 Hz tone, and the
    /// K-weighting's high-pass (38 Hz) treats it as one. The live meters at
    /// rate 0.92 x fs read the same as at 1x on a real 27.6 Hz tone, to 0.02
    /// dB, and not what the file reads at 1x.
    #[test]
    fn varispeed_loudness_is_heard_loudness() {
        let sr = 48000u32;
        let amp = 0.25;
        for s in [0.92, 1.08] {
            let file = tone(30.0, amp, sr, 12.0, true);
            let heard_tone = tone(30.0 * s, amp, sr, 12.0, true);
            // The same stretch of heard time: 6 s heard from 4 s heard in.
            let m = listen(&file, sr as f64 * s, i64::MAX, 4.0 * s, 10.0 * s);
            let want = listen(&heard_tone, sr as f64, i64::MAX, 4.0, 10.0);
            let at1x = listen(&file, sr as f64, i64::MAX, 4.0, 10.0);
            let (a, b, c) = (m.short_term.unwrap(), want.short_term.unwrap(), at1x.short_term.unwrap());
            println!("speed {s}: heard {a:.3}, reference {b:.3}, file at 1x {c:.3} LUFS");
            assert!((a - b).abs() < 0.02, "{a} vs {b}");
            assert!((a - c).abs() > 0.3);
            assert!((m.momentary.unwrap() - want.momentary.unwrap()).abs() < 0.02);
        }
    }

    /// A sine whose samples straddle its peaks: the sample peak reads low,
    /// the true peak must find the real crest (here 0 dBFS).
    #[test]
    fn true_peak_finds_intersample_peaks() {
        // fs/4 sine at 45 degrees phase: samples at +-0.707, true peak 1.0.
        let sr = 48000;
        let n = 4800;
        let mut samples = Vec::new();
        for i in 0..n {
            // Raised-cosine fades: an abrupt start would itself ring above
            // full scale on reconstruction (correctly), which isn't under test.
            let fade = (i.min(n - 1 - i) as f64 / 1000.0).min(1.0);
            let g = 0.5 - 0.5 * (PI * fade).cos();
            let v = ((2.0 * PI * 0.25 * i as f64 + PI / 4.0).sin() * g) as f32;
            samples.extend_from_slice(&[v, v]);
        }
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let f = FileLoudness::analyze(&t);
        println!("sample peak -3.01 dB, true peak {:.2} dBTP", f.true_peak_db);
        assert!(f.true_peak_db.abs() < 0.05, "true peak {}", f.true_peak_db);
    }
}

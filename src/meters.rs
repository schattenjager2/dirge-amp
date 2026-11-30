//! Level and loudness metering.
//!
//! Loudness follows ITU-R BS.1770-4 / EBU R128: K-weighting, momentary
//! (400 ms) and short-term (3 s) windows, gated integrated loudness, and
//! loudness range (EBU Tech 3342). Peaks are true peaks: 4x oversampled so
//! peaks between samples (what a DAC actually reconstructs) are caught.
//!
//! Whole-file values are computed once when a track loads; the live meters
//! read from the same per-block energies, so live and file figures agree.

use std::f64::consts::PI;

use crate::analysis::{Audio, Frames};
use crate::audio::Track;

/// Block size for stored K-weighted energies (10 ms resolution).
const BLOCK_SECS: f64 = 0.010;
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

/// Whole-file loudness figures and the per-block energies the live meters use.
pub struct FileLoudness {
    block_len: usize,
    /// K-weighted mean-square energy per 10 ms block, summed over channels.
    energy: Vec<f32>,
    pub integrated: Option<f64>,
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
        let integrated = gated_mean(&window_energies(&energy, blocks_per(0.4), blocks_per(0.1)), -10.0);
        let lra = loudness_range(&window_energies(&energy, blocks_per(3.0), blocks_per(0.1)));
        Self { block_len, energy, integrated, lra, true_peak_db: db(true_peak), env_peak, env_ms, hist: None, bands: Vec::new() }
    }

    /// Blocks [a, b) in overview column `k`, where columns of `span_s / per_span`
    /// seconds tile the track from 0. Exact integer arithmetic: a column's
    /// edges must not depend on where the strip has scrolled to, or float
    /// rounding moves an edge across a block boundary from one frame to the
    /// next and the column flickers (a loud neighbouring block in, then out).
    fn column_blocks(&self, sample_rate: u32, span_s: u32, per_span: usize, k: i64, len: usize) -> Option<(usize, usize)> {
        let edge = |k: i64| (k as i128 * span_s as i128 * sample_rate as i128).div_euclid(per_span as i128 * self.block_len as i128) as i64;
        let (a, b) = (edge(k), edge(k + 1));
        let b = b.max(a + 1);
        let (a, b) = (a.max(0), b.min(len as i64));
        (b > a).then_some((a as usize, b as usize))
    }

    /// Overview columns: `n` columns from column `first`, where `per_span`
    /// columns cover `span_s` seconds (column 0 starts at the top of the
    /// track). Each is (RMS, peak, stereo position, has audio): RMS from mean power
    /// over both channels, peak as the max, position as (R - L) / (R + L)
    /// power. Columns outside the file are empty.
    pub fn envelope(&self, sample_rate: u32, span_s: u32, per_span: usize, first: i64, n: usize, out: &mut Vec<[f32; 4]>) {
        out.clear();
        for c in 0..n {
            let Some((a, b)) = self.column_blocks(sample_rate, span_s, per_span, first + c as i64, self.env_peak.len()) else {
                out.push([0.0; 4]);
                continue;
            };
            let pk = self.env_peak[a..b].iter().copied().fold(0.0f32, f32::max);
            let (ml, mr) = self.env_ms[a..b].iter().fold((0.0f64, 0.0f64), |(l, r), m| (l + m[0] as f64, r + m[1] as f64));
            let k = (b - a) as f64;
            let rms = ((ml + mr) / (2.0 * k)).sqrt() as f32;
            let pan = if ml + mr > 1e-20 { ((mr - ml) / (mr + ml)) as f32 } else { 0.0 };
            out.push([rms, pk, pan, 1.0]);
        }
    }

    /// Split the file into the three crossover bands (in padded chunks, so
    /// the zero-phase filters never hold the whole file) and store each
    /// band's mean square per block.
    pub fn compute_bands(&mut self, track: &Track, xo: crate::analysis::Crossover) {
        let frames = track.frames() as i64;
        let bl = self.block_len as i64;
        let chunk = bl * 1000; // 10 s
        let pad = (track.sample_rate as i64 / 2).max(1);
        let mut out = Vec::with_capacity(self.env_ms.len());
        let mut a = 0;
        while a < frames {
            let b = (a + chunk).min(frames);
            let bands = crate::analysis::split_bands(track, a - pad, b + pad, xo);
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
                out.push(ms);
                s = e;
            }
            a = b;
        }
        self.bands = out;
    }

    /// Band overview columns, laid out as in `envelope`. Each is
    /// (low, mid, high, has audio), each band the loudest 10 ms RMS within
    /// the column, mapped from BAND_FLOOR_DB..0 dBFS to 0..1.
    pub fn band_envelope(&self, sample_rate: u32, span_s: u32, per_span: usize, first: i64, n: usize, out: &mut Vec<[f32; 4]>) {
        out.clear();
        let level = |ms: f32| ((10.0 * ms.max(1e-12).log10() - BAND_FLOOR_DB) / -BAND_FLOOR_DB).clamp(0.0, 1.0);
        for c in 0..n {
            let Some((a, b)) = self.column_blocks(sample_rate, span_s, per_span, first + c as i64, self.bands.len()) else {
                out.push([0.0; 4]);
                continue;
            };
            let mut m = [0f32; 3];
            for v in &self.bands[a..b] {
                for k in 0..3 {
                    m[k] = m[k].max(v[k]);
                }
            }
            out.push([level(m[0]), level(m[1]), level(m[2]), 1.0]);
        }
    }

    pub fn has_bands(&self) -> bool {
        !self.bands.is_empty()
    }

    /// Mean K-weighted energy over the `secs` ending at frame `pos`. Time
    /// outside the file counts as silence, as in a meter's sliding window,
    /// and so does everything from frame `heard` on (the output went quiet
    /// there; see analysis::Heard).
    fn window(&self, pos: f64, secs: f64, heard: f64) -> Option<f64> {
        let n = (secs / BLOCK_SECS).round() as i64;
        let end = (pos / self.block_len as f64).floor() as i64;
        let heard = (heard / self.block_len as f64).floor().min(i64::MAX as f64) as i64;
        let (a, b) = ((end - n).max(0), end.min(self.energy.len() as i64));
        if b <= a {
            return None;
        }
        let b = b.min(heard);
        if b <= a {
            return Some(0.0);
        }
        if b <= a {
            return None;
        }
        let sum: f64 = self.energy[a as usize..b as usize].iter().map(|&e| e as f64).sum();
        Some(sum / n as f64)
    }

    pub fn momentary(&self, pos: f64, heard: f64) -> Option<f64> {
        self.window(pos, 0.4, heard).map(lufs)
    }

    pub fn short_term(&self, pos: f64, heard: f64) -> Option<f64> {
        self.window(pos, 3.0, heard).map(lufs)
    }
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
    /// Highest momentary loudness since the track loaded (or last seek).
    pub momentary_max: Option<f64>,
    last_pos: f64,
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
        }
    }

    pub fn reset(&mut self) {
        *self = Self { tp: TruePeak::new(), ..Self::new() };
    }

    /// Continue from `pos` without treating the step as a seek.
    pub fn rebase(&mut self, pos: f64) {
        self.last_pos = pos;
    }

    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, file: Option<&FileLoudness>, pos: f64, dt: f32) {
        let sr = track.rate() as f64;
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

        let heard = track.heard_end();
        self.momentary = file.and_then(|f| f.momentary(pos, heard)).filter(|&l| l > ABS_GATE_LUFS);
        self.short_term = file.and_then(|f| f.short_term(pos, heard)).filter(|&l| l > ABS_GATE_LUFS);
        if let Some(m) = self.momentary {
            self.momentary_max = Some(self.momentary_max.map_or(m, |x| x.max(m)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, amp: f64, sr: u32, secs: f64, stereo: bool) -> Track {
        let n = (sr as f64 * secs) as usize;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (amp * (2.0 * PI * freq * i as f64 / sr as f64).sin()) as f32;
            samples.extend_from_slice(&[v, if stereo { v } else { 0.0 }]);
        }
        Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() }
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

    /// EBU Tech 3341 case 1: stereo 1 kHz sine at -23 dBFS reads -23.0 LUFS
    /// momentary, short-term and integrated, with LRA 0.
    #[test]
    fn ebu_minus_23() {
        for sr in [44100, 48000] {
            let amp = 10f64.powf(-23.0 / 20.0);
            let t = tone(1000.0, amp, sr, 20.0, true);
            let f = FileLoudness::analyze(&t);
            let i = f.integrated.unwrap();
            let pos = 10.0 * sr as f64;
            println!("{sr} Hz: I {i:.2}, M {:.2}, S {:.2}, LRA {:.2}", f.momentary(pos, f64::INFINITY).unwrap(), f.short_term(pos, f64::INFINITY).unwrap(), f.lra.unwrap());
            assert!((i + 23.0).abs() < 0.1, "integrated {i}");
            assert!((f.momentary(pos, f64::INFINITY).unwrap() + 23.0).abs() < 0.1);
            assert!((f.short_term(pos, f64::INFINITY).unwrap() + 23.0).abs() < 0.1);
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
        let f = FileLoudness::analyze(&t);
        let p = 10.0 * sr as f64;
        let at = |s: f64| p + s * sr as f64;
        let m = |s: f64| f.momentary(at(s), p);
        assert!((m(0.2).unwrap() + 26.0).abs() < 0.2, "momentary after 200 ms: {:?}", m(0.2));
        assert!(f.momentary(at(0.45), p).filter(|&l| l > ABS_GATE_LUFS).is_none());
        assert!(f.short_term(at(0.45), p).is_some_and(|l| l > -25.0));

        let heard = crate::analysis::Heard { track: &t, end: p as i64 };
        let mut mt = Meters::new();
        let mut pos = p - 0.1 * sr as f64;
        let mut peaks = Vec::new();
        for _ in 0..60 {
            pos += sr as f64 / 60.0;
            mt.update(&heard, Some(&f), pos, 1.0 / 60.0);
            peaks.push(mt.peak[0]);
        }
        // Full level just before the pause, then a steady fall, not a drop.
        assert!((peaks[4] + 23.0).abs() < 0.5, "{:?}", &peaks[..8]);
        assert!(peaks[10] > -30.0 && peaks[10] < peaks[4], "{:?}", &peaks[..12]);
        assert!(mt.momentary.is_none());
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

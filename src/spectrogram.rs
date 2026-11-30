//! Scrolling spectrogram analysis.
//!
//! Columns are STFT slices anchored to absolute track time (column k is
//! centered on frame k * hop), so the picture never depends on frame timing,
//! and after a seek the history can be recomputed exactly from the file.
//! Each cell holds (level in dB, stereo position): level is the mid signal,
//! calibrated like the spectrum analyzer (a full-scale sine reads 0 dB);
//! position is the power balance between R and L at that frequency.

use std::sync::Arc;
use std::time::{Duration, Instant};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::analysis::{F_MAX, F_MIN};
use crate::audio::Track;

pub const COLS: usize = 1024;
pub const ROWS: usize = 768;
pub const SILENT_DB: f32 = -200.0;
const WINDOW: usize = 4096;
const PAD: usize = 4;
/// Per-frame time budget for repainting history after a seek or change.
const BACKFILL_BUDGET: Duration = Duration::from_millis(5);
const MAX_NEW_PER_FRAME: i64 = 64;

/// How each display row maps onto FFT bins.
enum RowMap {
    /// The row spans several bins: aggregate bins [a, b].
    Range(usize, usize),
    /// The row is narrower than a bin: interpolate at this fractional bin.
    At(f32),
    /// Above the Nyquist frequency of what's heard.
    Silent,
}

pub struct Spectrogram {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    amp_scale: f32,
    inputs: [Vec<f32>; 2],
    outputs: [Vec<Complex<f32>>; 2],
    scratch: Vec<Complex<f32>>,
    mid_db: Vec<f32>,
    rows: Vec<RowMap>,
    row_freq: Vec<f32>,
    /// The file's rate (columns are laid out in its time: tape time), and
    /// the rate it's heard at, which the rows' frequencies are mapped for.
    sample_rate: u32,
    heard_rate: f64,
    /// Frequency above which the speakers get nothing (see Heard::limit).
    limit: f64,
    /// Track frames between columns.
    pub hop: f64,
    /// Newest column computed, and the oldest column filled in so far.
    newest: Option<i64>,
    oldest: i64,
    /// Settings the stored columns were computed with; a change repaints.
    key: Option<(u64, u32)>,
    /// Columns to upload this frame: (ring slot, ROWS cells of (dB, pan)).
    pub uploads: Vec<(usize, Vec<[f32; 2]>)>,
    /// Set when the whole ring must be cleared before uploads.
    pub reset: bool,
}

impl Spectrogram {
    pub fn new() -> Self {
        let fft_len = WINDOW * PAD;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(fft_len);
        // 4-term Blackman-Harris, as in the spectrum analyzer.
        let window = crate::analysis::blackman_harris(WINDOW);
        let wsum: f32 = window.iter().sum();
        Self {
            inputs: [fft.make_input_vec(), fft.make_input_vec()],
            outputs: [fft.make_output_vec(), fft.make_output_vec()],
            scratch: fft.make_scratch_vec(),
            mid_db: vec![0.0; fft_len / 2 + 1],
            fft,
            window,
            amp_scale: 2.0 / wsum,
            rows: Vec::new(),
            row_freq: Vec::new(),
            sample_rate: 0,
            heard_rate: 0.0,
            limit: f64::INFINITY,
            hop: 1.0,
            newest: None,
            oldest: 0,
            key: None,
            uploads: Vec::new(),
            reset: true,
        }
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Index of the newest column in the ring, and how far "now" is past it
    /// (0-1 columns), for smooth scrolling.
    pub fn head(&self, pos: f64) -> (usize, f32) {
        let k = self.newest.unwrap_or(0);
        let frac = ((pos / self.hop) - k as f64).clamp(0.0, 1.0) as f32;
        (k.rem_euclid(COLS as i64) as usize, frac)
    }

    fn map_rows(&mut self, sr: f64) {
        self.heard_rate = sr;
        // The window spans the same heard time at any speed (see
        // analysis::heard_window).
        if self.sample_rate > 0 {
            let n = crate::analysis::heard_window(WINDOW, sr / self.sample_rate as f64, WINDOW * PAD);
            if n != self.window.len() {
                self.window = crate::analysis::blackman_harris(n);
                self.amp_scale = 2.0 / self.window.iter().sum::<f32>();
            }
        }
        let hz_per_bin = (sr / (WINDOW * PAD) as f64) as f32;
        let nbins = WINDOW * PAD / 2 + 1;
        let ratio = F_MAX / F_MIN;
        self.rows.clear();
        self.row_freq.clear();
        for r in 0..ROWS {
            // Row r covers [lo, hi] on a log axis; row 0 is the lowest.
            let lo = F_MIN * ratio.powf(r as f32 / ROWS as f32);
            let hi = F_MIN * ratio.powf((r + 1) as f32 / ROWS as f32);
            let mid = (lo * hi).sqrt();
            self.row_freq.push(mid);
            let (a, b) = (lo / hz_per_bin, hi / hz_per_bin);
            self.rows.push(if a >= (nbins - 1) as f32 || lo as f64 >= self.limit {
                // Above the Nyquist frequency of what's heard, or the
                // playback filter's cutoff (`limit`): nothing there.
                RowMap::Silent
            } else if b - a >= 1.0 {
                RowMap::Range(a.ceil() as usize, (b.floor() as usize).min(nbins - 1))
            } else {
                RowMap::At(mid / hz_per_bin)
            });
        }
    }

    /// Compute new columns up to `pos` (and backfill history within a time
    /// budget). `heard_rate` is the file's rate times the playback speed:
    /// each column is analyzed as heard when it's drawn, so a speed change
    /// shows in the history as it happened (a repaint after a seek uses the
    /// speed then). `span_secs` is the visible span of tape time; `tilt` is
    /// dB/octave around 1 kHz, as on the spectrum.
    pub fn update(&mut self, track: &Track, heard_rate: f64, limit: f64, pos: f64, span_secs: f64, tilt: f32) {
        self.uploads.clear();
        self.reset = false;
        if self.sample_rate != track.sample_rate {
            self.sample_rate = track.sample_rate;
            self.key = None;
            self.heard_rate = 0.0;
        }
        if self.heard_rate != heard_rate || self.limit != limit {
            self.limit = limit;
            self.map_rows(heard_rate);
        }
        let key = (span_secs.to_bits(), tilt.to_bits());
        let now_k = (pos / self.hop).floor() as i64;
        let fresh = self.key != Some(key)
            // A seek, or a long gap (e.g. the panel was hidden): repaint
            // smoothly via backfill rather than computing it all this frame.
            || self.newest.is_none_or(|n| n - now_k > MAX_NEW_PER_FRAME || now_k - n > MAX_NEW_PER_FRAME);
        if fresh {
            self.key = Some(key);
            self.hop = span_secs * track.sample_rate as f64 / COLS as f64;
            let now_k = (pos / self.hop).floor() as i64;
            self.newest = Some(now_k - 1);
            self.oldest = now_k;
            self.reset = true;
        }
        let now_k = (pos / self.hop).floor() as i64;
        if let Some(n) = self.newest.filter(|&n| now_k < n) {
            // Stepped back (the record pulled back by hand): the columns up to
            // now are still here, except those whose ring slots newer columns
            // took over; backfill repaints those.
            self.oldest = self.oldest.max(n - COLS as i64 + 1);
            self.newest = Some(now_k);
        }
        let started = Instant::now();
        // New columns first: the present is always current.
        let newest = self.newest.unwrap_or(now_k - 1);
        for k in newest + 1..=now_k {
            let col = self.column(track, k, tilt);
            self.uploads.push((k.rem_euclid(COLS as i64) as usize, col));
        }
        self.newest = Some(now_k);
        // Then paint history in from right to left, a slice per frame.
        let limit = now_k - COLS as i64 + 1;
        while self.oldest > limit && started.elapsed() < BACKFILL_BUDGET {
            self.oldest -= 1;
            let col = self.column(track, self.oldest, tilt);
            self.uploads.push((self.oldest.rem_euclid(COLS as i64) as usize, col));
        }
    }

    fn column(&mut self, track: &Track, k: i64, tilt: f32) -> Vec<[f32; 2]> {
        let center = (k as f64 * self.hop) as i64;
        if center < 0 {
            return vec![[SILENT_DB, 0.0]; ROWS];
        }
        let n = self.window.len();
        let start = center - n as i64 / 2;
        for (i, w) in self.window.iter().enumerate() {
            let (l, r) = track.frame(start + i as i64);
            self.inputs[0][i] = l * w;
            self.inputs[1][i] = r * w;
        }
        for c in 0..2 {
            self.inputs[c][n..].fill(0.0);
            self.fft
                .process_with_scratch(&mut self.inputs[c], &mut self.outputs[c], &mut self.scratch)
                .expect("fft");
        }
        let (xl, xr) = (&self.outputs[0], &self.outputs[1]);
        for (i, db) in self.mid_db.iter_mut().enumerate() {
            let amp = (xl[i] + xr[i]).norm() * 0.5 * self.amp_scale;
            *db = 20.0 * (amp + 1e-10).log10();
        }
        let pan = |a: usize, b: usize| {
            let (mut pl, mut pr) = (0.0f32, 0.0f32);
            for i in a..=b {
                pl += xl[i].norm_sqr();
                pr += xr[i].norm_sqr();
            }
            if pl + pr > 1e-20 { (pr - pl) / (pr + pl) } else { 0.0 }
        };
        let mut out = Vec::with_capacity(ROWS);
        for (r, map) in self.rows.iter().enumerate() {
            let (db, p) = match *map {
                RowMap::Range(a, b) => {
                    let b = b.max(a);
                    let db = self.mid_db[a..=b].iter().copied().fold(f32::MIN, f32::max);
                    (db, pan(a, b))
                }
                RowMap::At(x) => {
                    let i = x.round() as usize;
                    (crate::analysis::catmull_rom(&self.mid_db, x), pan(i, i))
                }
                RowMap::Silent => {
                    out.push([SILENT_DB, 0.0]);
                    continue;
                }
            };
            out.push([db + tilt * (self.row_freq[r] / 1000.0).log2(), p]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// A full-scale 1 kHz tone, hard left: the row containing 1 kHz reads
    /// ~0 dB of *mid* level (-6 dB, since mid = (L+R)/2) and pan -1.
    #[test]
    fn calibrated_level_and_pan() {
        let sr = 48000;
        let n = sr as usize;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (2.0 * PI * 1000.0 * i as f64 / sr as f64).sin() as f32;
            samples.extend_from_slice(&[v, 0.0]);
        }
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let mut s = Spectrogram::new();
        s.map_rows(sr as f64);
        s.hop = 480.0;
        let col = s.column(&t, 50, 0.0);
        let (r, cell) = col.iter().enumerate().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).unwrap();
        println!("peak row {r} ({:.0} Hz): {:.2} dB, pan {:.3}", s.row_freq[r], cell[0], cell[1]);
        assert!((s.row_freq[r] - 1000.0).abs() < 15.0);
        assert!((cell[0] + 6.02).abs() < 0.1);
        assert!((cell[1] + 1.0).abs() < 1e-3);
    }

    /// Varispeed: the rows are mapped for the heard rate, so a 1000/1.08 Hz
    /// tone heard at 1.08x peaks in the 1 kHz row.
    #[test]
    fn rows_hear_varispeed() {
        let sr = 48000u32;
        let peak_row = |f: f64, rate: f64| {
            let samples = (0..sr as usize).flat_map(|i| { let v = (2.0 * PI * f * i as f64 / sr as f64).sin() as f32 * 0.5; [v, v] }).collect();
            let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
            let mut s = Spectrogram::new();
            s.map_rows(rate);
            s.hop = 480.0;
            let col = s.column(&t, 50, 0.0);
            col.iter().enumerate().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).unwrap().0
        };
        let want = peak_row(1000.0, sr as f64);
        for s in [0.92, 1.08] {
            let got = peak_row(1000.0 / s, sr as f64 * s);
            assert!(got.abs_diff(want) <= 1, "speed {s}: row {got}, want {want}");
        }
    }
}

//! Sample histogram: how often each sample value occurs, per channel.
//!
//! Rows run from +1 (top) through 0 (center) to -1 (bottom). Two vertical
//! scales:
//! - Linear: rows evenly spaced in sample value. Shows limiter ceilings,
//!   clipping, asymmetry and DC offset.
//! - Log: rows evenly spaced in dBFS (0 to -120 dB) on each side of the
//!   center, which holds exact zeros (digital silence). At low levels the
//!   individual quantization steps of the file's bit depth separate into
//!   distinct lines.
//!
//! Values beyond full scale (float files) are counted in the outermost row.
//! The live histogram covers a rolling window of recent audio and is kept
//! exact by adding samples as they enter and removing them as they leave.

use crate::audio::Track;

pub const ROWS: usize = 1025;
const CENTER: usize = ROWS / 2;
/// Log scale floor.
pub const DB_FLOOR: f64 = -120.0;
/// Density axis: log10 of (fraction of samples in a row), from LO at the
/// center line to HI at the panel edge.
pub const DECADE_LO: f32 = -7.0;
pub const DECADE_HI: f32 = -1.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scale {
    Linear,
    Log,
}

impl Scale {
    pub const ALL: [Scale; 2] = [Scale::Linear, Scale::Log];
}

/// Row of a sample value.
#[inline]
pub fn row(v: f32, scale: Scale) -> usize {
    match scale {
        Scale::Linear => {
            let r = ((1.0 - v.clamp(-1.0, 1.0)) * 0.5 * (ROWS - 1) as f32).round();
            r as usize
        }
        Scale::Log => {
            if v == 0.0 {
                return CENTER;
            }
            let db = 20.0 * (v.abs() as f64).log10();
            // 0..1 from the floor to full scale.
            let t = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
            let k = (t * (CENTER as f64 - 1e-6)).floor() as usize; // 0..CENTER-1
            if v > 0.0 { CENTER - 1 - k } else { CENTER + 1 + k }
        }
    }
}

/// Fractional row position (0 = top edge, ROWS = bottom edge) of the center
/// of the row holding value `v` (log scale: `v` in dBFS with sign `pos`).
pub fn label_row_linear(v: f32) -> f32 {
    (1.0 - v) * 0.5 * (ROWS - 1) as f32 + 0.5
}

pub fn label_row_db(db: f64, positive: bool) -> f32 {
    let t = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
    let k = (t * CENTER as f64) as f32;
    if positive { CENTER as f32 - k } else { CENTER as f32 + 1.0 + k }
}

/// Panel area used by the histogram, inside the left panel `r` (gutters for
/// the value scale at left and decade labels below); `unit` is canvas px per
/// 4K px.
pub fn field(r: [f32; 4], unit: f32) -> [f32; 4] {
    let (l, rt, t, b) = (120.0 * unit, 40.0 * unit, 64.0 * unit, 72.0 * unit);
    [r[0] + l, r[1] + t, r[2] - l - rt, r[3] - t - b]
}

#[derive(Clone)]
pub struct Histogram {
    pub scale: Scale,
    pub counts: [Vec<u64>; 2],
    /// Samples counted per channel.
    pub total: u64,
}

impl Histogram {
    pub fn new(scale: Scale) -> Self {
        Self { scale, counts: [vec![0; ROWS], vec![0; ROWS]], total: 0 }
    }

    fn clear(&mut self) {
        self.counts.iter_mut().for_each(|c| c.fill(0));
        self.total = 0;
    }

    #[inline]
    fn add(&mut self, l: f32, r: f32) {
        self.counts[0][row(l, self.scale)] += 1;
        self.counts[1][row(r, self.scale)] += 1;
        self.total += 1;
    }

    #[inline]
    fn remove(&mut self, l: f32, r: f32) {
        self.counts[0][row(l, self.scale)] -= 1;
        self.counts[1][row(r, self.scale)] -= 1;
        self.total -= 1;
    }

    fn add_range(&mut self, track: &Track, a: i64, b: i64) {
        for i in a..b {
            let (l, r) = track.frame(i);
            self.add(l, r);
        }
    }

    pub fn of_track(track: &Track, scale: Scale) -> Self {
        let mut h = Self::new(scale);
        h.add_range(track, 0, track.frames() as i64);
        h
    }

    /// Per row: (L, R) fraction of samples.
    pub fn densities(&self, out: &mut Vec<[f32; 2]>) {
        out.clear();
        let n = self.total.max(1) as f64;
        out.extend(
            (0..ROWS).map(|i| [(self.counts[0][i] as f64 / n) as f32, (self.counts[1][i] as f64 / n) as f32]),
        );
    }
}

/// Histogram over the most recent `window` seconds of playback.
pub struct Rolling {
    pub hist: Histogram,
    /// Counted frame range [from, to).
    range: Option<(i64, i64)>,
    key: Option<(Scale, u64, u32)>,
}

impl Rolling {
    pub fn new() -> Self {
        Self { hist: Histogram::new(Scale::Linear), range: None, key: None }
    }

    pub fn reset(&mut self) {
        self.range = None;
    }

    pub fn update(&mut self, track: &Track, pos: f64, window: f64, scale: Scale) {
        let key = (scale, window.to_bits(), track.sample_rate);
        let to = (pos.floor() as i64).clamp(0, track.frames() as i64);
        let from = (to - (window * track.sample_rate as f64) as i64).max(0);
        let rebuild = self.key != Some(key)
            || self.range.is_none_or(|(f, t)| from < f || to < t || from >= t);
        if rebuild {
            self.key = Some(key);
            self.hist.scale = scale;
            self.hist.clear();
            self.hist.add_range(track, from, to);
        } else {
            let (f, t) = self.range.unwrap();
            self.hist.add_range(track, t, to);
            for i in f..from {
                let (l, r) = track.frame(i);
                self.hist.remove(l, r);
            }
        }
        self.range = Some((from, to));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows() {
        assert_eq!(row(1.0, Scale::Linear), 0);
        assert_eq!(row(0.0, Scale::Linear), CENTER);
        assert_eq!(row(-1.0, Scale::Linear), ROWS - 1);
        assert_eq!(row(0.0, Scale::Log), CENTER);
        assert_eq!(row(1.0, Scale::Log), 0);
        assert_eq!(row(-1.0, Scale::Log), ROWS - 1);
        // 16-bit LSBs land in distinct rows near the floor.
        let lsb = 1.0 / 32768.0;
        let rs: Vec<usize> = (1..=8).map(|k| row(k as f32 * lsb, Scale::Log)).collect();
        assert!(rs.windows(2).all(|w| w[0] > w[1]), "{rs:?}");
    }

    /// The rolling window matches a histogram counted from scratch.
    #[test]
    fn rolling_is_exact() {
        let sr = 1000;
        let samples: Vec<f32> = (0..20_000).map(|i| ((i * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let mut r = Rolling::new();
        for step in 0..40 {
            r.update(&t, step as f64 * 237.0, 2.0, Scale::Linear);
        }
        let mut fresh = Rolling::new();
        fresh.update(&t, 39.0 * 237.0, 2.0, Scale::Linear);
        assert_eq!(r.hist.counts, fresh.hist.counts);
        assert_eq!(r.hist.total, 2000);
    }
}

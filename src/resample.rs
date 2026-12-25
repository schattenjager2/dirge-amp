//! Band-limited interpolation for playback at any speed (J. O. Smith,
//! "Digital Audio Resampling", the algorithm behind libsamplerate's and
//! SoX's sinc resamplers).
//!
//! One Kaiser-windowed sinc is tabulated very finely, once. To read the
//! track at a fractional position it's centred there and evaluated at each
//! nearby input sample. Playing faster than the output rate can carry
//! (ratio > 1: the record sped up, or a file at a higher rate than the
//! device), the same kernel is stretched in time by the ratio, which lowers
//! its cutoff to exactly the output's Nyquist frequency: whatever would land
//! above it is removed instead of folding back down as aliasing. So every
//! speed gets its own exact filter, with no steps between speeds.
//!
//! Design: stopband from the output's Nyquist frequency up, at least
//! STOPBAND_DB down; passband flat to 0.467 of the rate (20.6 kHz at
//! 44.1 kHz, 22.4 kHz at 48 kHz). `dirge-amp --resample-test` measures it.

use crate::audio::Track;

/// Zero crossings of the sinc kept on each side of the centre. More is a
/// narrower transition band (a flat passband closer to Nyquist) for more
/// taps: 2 * NZ / RHO taps at speeds up to 1x, times the ratio above.
const NZ: usize = 100;
/// Table points per zero crossing (linearly interpolated between).
const L: usize = 4096;
/// Kaiser window design attenuation (dB).
const STOPBAND_DB: f64 = 140.0;

/// Cutoff as a fraction of Nyquist, chosen so the transition band (width
/// from the Kaiser design formula) ends exactly at Nyquist.
fn rho() -> f64 {
    let a = STOPBAND_DB - 7.95;
    // Transition width (cycles/sample) = a / (14.36 * taps), taps = 2 NZ / rho;
    // 0.5 rho + width / 2 = 0.5.
    0.5 / (0.5 + a / (57.44 * NZ as f64))
}

/// The frequency (Hz, as heard) where playback through the interpolator
/// cuts off (its -6 dB point): content above it doesn't reach the speakers.
/// `speed` is the platter's; the device rate bounds it when speeding up,
/// the file's band when slowing down.
pub fn heard_limit(file_rate: f64, device_rate: f64, speed: f64) -> f64 {
    0.5 * rho() * device_rate.min(file_rate * speed.abs())
}

fn kaiser_beta(a: f64) -> f64 {
    if a > 50.0 { 0.1102 * (a - 8.7) } else { 0.5842 * (a - 21.0).powf(0.4) + 0.07886 * (a - 21.0) }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-17 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

/// The one interpolator (its table takes a moment to build), shared by every
/// player.
pub fn shared() -> &'static Interpolator {
    static I: std::sync::OnceLock<Interpolator> = std::sync::OnceLock::new();
    I.get_or_init(Interpolator::new)
}

pub struct Interpolator {
    /// One side of the kernel, h(u) for u = 0 .. NZ zero crossings in steps
    /// of 1 / L, each with the difference to the next point (side by side:
    /// one memory fetch per tap).
    table: Vec<[f32; 2]>,
    rho: f64,
}

impl Default for Interpolator {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpolator {
    pub fn new() -> Self {
        let beta = kaiser_beta(STOPBAND_DB);
        let i0b = bessel_i0(beta);
        let n = NZ * L;
        let h: Vec<f64> = (0..=n)
            .map(|j| {
                let u = j as f64 / L as f64;
                let sinc = if j == 0 { 1.0 } else { (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u) };
                let r = u / NZ as f64;
                let w = if r < 1.0 { bessel_i0(beta * (1.0 - r * r).sqrt()) / i0b } else { 0.0 };
                sinc * w
            })
            .collect();
        let table = (0..=n).map(|j| [h[j] as f32, if j < n { (h[j + 1] - h[j]) as f32 } else { 0.0 }]).collect();
        Self { table, rho: rho() }
    }

    /// The track's stereo frame at fractional position `pos`, for playback
    /// moving `ratio` input frames per output frame (sign ignored).
    #[inline]
    pub fn at(&self, track: &Track, pos: f64, ratio: f64) -> (f32, f32) {
        self.at_seam(track, None, None, pos, ratio)
    }

    /// As `at`, on a tape: `track` with the tracks spliced before and after
    /// it (where there are), so near a join the kernel reads on across it
    /// into the neighbour's samples, as the tape runs, rather than into
    /// silence.
    #[inline]
    pub fn at_seam(&self, track: &Track, before: Option<&Track>, after: Option<&Track>, pos: f64, ratio: f64) -> (f32, f32) {
        // Kernel scale: zero crossings per input sample.
        let scale = self.rho / ratio.abs().max(1.0);
        let reach = NZ as f64 / scale;
        let lo = (pos - reach).ceil() as i64;
        let hi = (pos + reach).floor() as i64;
        let frames = track.frames() as i64;
        // Table position in 32.32 fixed point: exact stepping, cheap index.
        const ONE: f64 = (1u64 << 32) as f64;
        let step = (scale * L as f64 * ONE) as u64;
        let end = (NZ * L) as u64;
        let tab = |u: u64| -> f64 {
            let j = (u >> 32) as usize;
            let w = (u & 0xffff_ffff) as f64 * (1.0 / ONE);
            let [v, d] = self.table[j];
            v as f64 + d as f64 * w
        };
        let s = &track.samples;
        let (mut l, mut r) = (0.0f64, 0.0f64);
        let c = pos.floor() as i64;
        let u_left = ((pos - c as f64) * scale * L as f64 * ONE) as u64;
        let u_right = ((c as f64 + 1.0 - pos) * scale * L as f64 * ONE) as u64;
        if lo >= 0 && hi < frames {
            // Whole kernel inside the track.
            let (mut k, mut u) = (c as usize, u_left);
            while (u >> 32) < end {
                let h = tab(u);
                l += s[2 * k] as f64 * h;
                r += s[2 * k + 1] as f64 * h;
                if k == 0 {
                    break;
                }
                k -= 1;
                u += step;
            }
            let (mut k, mut u) = (c as usize + 1, u_right);
            while (u >> 32) < end && k < frames as usize {
                let h = tab(u);
                l += s[2 * k] as f64 * h;
                r += s[2 * k + 1] as f64 * h;
                k += 1;
                u += step;
            }
        } else {
            // Near the ends: on into the neighbour across the join, or
            // silence where there's none.
            let frame = |k: i64| -> (f32, f32) {
                if k < 0 {
                    before.map_or((0.0, 0.0), |t| t.frame(t.frames() as i64 + k))
                } else if k >= frames {
                    after.map_or((0.0, 0.0), |t| t.frame(k - frames))
                } else {
                    track.frame(k)
                }
            };
            let (mut k, mut u) = (c, u_left);
            while (u >> 32) < end {
                let h = tab(u);
                let (a, b) = frame(k);
                l += a as f64 * h;
                r += b as f64 * h;
                k -= 1;
                u += step;
            }
            let (mut k, mut u) = (c + 1, u_right);
            while (u >> 32) < end {
                let h = tab(u);
                let (a, b) = frame(k);
                l += a as f64 * h;
                r += b as f64 * h;
                k += 1;
                u += step;
            }
        }
        ((l * scale) as f32, (r * scale) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn tone(f: f64, sr: f64, n: usize) -> Track {
        let samples = (0..n).flat_map(|i| { let v = ((TAU * f * i as f64 / sr).sin() * 0.5) as f32; [v, v] }).collect();
        Track { name: "t".into(), sample_rate: sr as u32, samples, info: Default::default() }
    }

    /// Residual (dB below the tone) of `t` played at `ratio` against the
    /// exact tone `f`, gain and phase included.
    fn residual(t: &Track, f: f64, ratio: f64) -> f64 {
        let k = Interpolator::new();
        let sr = t.sample_rate as f64;
        let (mut err, mut sig) = (0.0, 0.0);
        for j in 0..20000 {
            let p = 1000.37 + j as f64 * ratio;
            let want = (TAU * f * p / sr).sin() * 0.5;
            err += (k.at(t, p, ratio).0 as f64 - want).powi(2);
            sig += want * want;
        }
        10.0 * (err / sig).log10()
    }

    /// 44.1 -> 48 kHz, and varispeed +8% and -8%: tones up to 18-19 kHz out
    /// (file content up to 20.6 kHz is the flat band at 44.1 kHz)
    /// come out exact to better than -140 dB (gain and phase included).
    #[test]
    fn varispeed_is_exact() {
        for (ratio, f) in [
            (44100.0 / 48000.0, 1000.0),
            (1.08, 1000.0),
            (1.08, 19000.0 / 1.08),
            (0.92, 1000.0),
            (0.92, 18000.0 / 0.92),
            // The platter's slow speeds (45 at 33, half), at the pitch's ends.
            (20.0 / 27.0, 1000.0),
            (20.0 / 27.0 * 1.08, 19000.0),
            (0.5, 40.0),
            (0.5 * 0.92, 18000.0 / 0.92),
        ] {
            let db = residual(&tone(f, 44100.0, 50000), f, ratio);
            assert!(db < -140.0, "ratio {ratio} f {f}: {db:.1} dB");
        }
    }

    /// At +8%, a tone pushed above the output's Nyquist frequency is removed
    /// (below -135 dB) instead of folding back down.
    #[test]
    fn no_aliasing() {
        let k = Interpolator::new();
        let t = tone(21000.0, 44100.0, 50000);
        let mut sum = 0.0;
        for j in 0..20000 {
            let y = k.at(&t, 1000.0 + j as f64 * 1.08, 1.08).0 as f64;
            sum += y * y;
        }
        let db = 10.0 * (sum / 20000.0 / 0.125).log10();
        assert!(db < -135.0, "{db:.1} dB");
    }
}

//! Waveform scope acquisition: turns successive sweeps into what the panel
//! draws, the way a digital storage scope's acquisition modes do.

use crate::analysis::{self, Audio, Crossover, Frames};

/// Where each sweep starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    /// Wherever the clock says: the latest stretch, ending at the needle.
    Free,
    /// At the steepest rising zero crossing of the signal shown (its mid,
    /// lightly smoothed), so a repeating wave stands still.
    Trace,
    /// The same, found on the low band (below the crossover), whatever's
    /// shown: the bass holds the frame, and the rest rides on it.
    Low,
}

impl Trigger {
    pub fn next(self) -> Self {
        match self {
            Self::Free => Self::Trace,
            Self::Trace => Self::Low,
            Self::Low => Self::Free,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acquisition {
    /// The latest sweep, as captured.
    Sample,
    /// Running mean of recent sweeps: repeating (trigger-locked) content is
    /// reinforced, everything uncorrelated with it cancels toward zero.
    Average,
    /// The latest sweep inside a band showing the min/max reached by recent
    /// sweeps at each point in time.
    Envelope,
}

impl Acquisition {
    pub fn next(self) -> Self {
        match self {
            Self::Sample => Self::Average,
            Self::Average => Self::Envelope,
            Self::Envelope => Self::Sample,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lanes {
    /// Upper lane left, lower lane right.
    LeftRight,
    /// Upper lane mid (L+R)/2, lower lane side (L-R)/2. Mono content leaves
    /// the side lane flat; stereo width shows up as its own waveform.
    MidSide,
    /// One lane: mid (L+R)/2, the whole panel's height (compact mode).
    Mono,
}

/// Which part of the spectrum the scope shows (see analysis::split_bands).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Band {
    Full,
    Low,
    Mid,
    High,
    /// All three bands as mono lanes, high on top and low at the bottom like
    /// a mixer's EQ column, triggered on the low band.
    Stack,
}

impl Band {
    pub const ALL: [Band; 5] = [Band::Full, Band::Low, Band::Mid, Band::High, Band::Stack];

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|b| *b == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    pub fn lanes(self) -> usize {
        if self == Band::Stack { 3 } else { 2 }
    }
}

pub struct ScopeParams {
    pub span: f64,
    pub points: usize,
    pub trigger: Trigger,
    pub lanes: Lanes,
    pub band: Band,
    pub crossover: Crossover,
    pub acquisition: Acquisition,
    /// Number of sweeps the average / envelope remembers.
    pub depth: u32,
}

type Key = (usize, Lanes, Band, u64, u32, u32);

#[derive(Default)]
pub struct Scope {
    lanes: usize,
    // Point-major: index = point * lanes + lane.
    raw: Vec<f32>,
    avg: Vec<f32>,
    lo: Vec<f32>,
    hi: Vec<f32>,
    /// Per point and lane (index = point * lanes + lane): (trace, low, high, 0).
    pub out: Vec<[f32; 4]>,
    sweeps: u32,
    /// Settings the accumulated state belongs to; a change starts fresh.
    key: Option<Key>,
    last_pos: f64,
}

impl Scope {
    pub fn reset(&mut self) {
        self.key = None;
    }

    pub fn lanes(&self) -> usize {
        self.lanes.max(1)
    }

    /// Continue from `pos` without treating the step as a seek.
    pub fn rebase(&mut self, pos: f64) {
        self.last_pos = pos;
    }

    /// Positions move by `d` frames (across a splice): carry on from there.
    pub fn shift(&mut self, d: f64) {
        self.last_pos += d;
    }

    pub fn update<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, p: &ScopeParams) {
        let key: Key = (
            p.points,
            p.lanes,
            p.band,
            p.span.to_bits(),
            p.crossover.low_hz.to_bits(),
            p.crossover.high_hz.to_bits(),
        );
        let jumped = pos < self.last_pos || pos - self.last_pos > 0.25 * track.rate();
        let fresh = self.key != Some(key) || jumped;
        let advanced = pos != self.last_pos;
        self.last_pos = pos;
        // Paused: hold the last acquisition (but still rebuild the output
        // below, so mode changes show immediately).
        if advanced || fresh {
            self.acquire(track, pos, p, key, fresh);
        }
        self.out.clear();
        for i in 0..self.raw.len() {
            let trace = match p.acquisition {
                Acquisition::Average => self.avg[i],
                _ => self.raw[i],
            };
            self.out.push([trace, self.lo[i], self.hi[i], 0.0]);
        }
    }

    fn acquire<A: Audio + ?Sized>(&mut self, track: &A, pos: f64, p: &ScopeParams, key: Key, fresh: bool) {
        self.lanes = if p.lanes == Lanes::Mono && p.band != Band::Stack { 1 } else { p.band.lanes() };
        self.raw.clear();
        let sr = track.rate();
        let step = p.span / (p.points - 1) as f64;

        let trig = p.trigger != Trigger::Free;
        if p.band == Band::Full && p.trigger != Trigger::Low {
            let start = analysis::sweep_start(track, sr, pos, p.span, trig);
            self.sweep_stereo(track, start, step, p);
        } else {
            // Filter a padded excerpt covering the trigger search and sweep, so
            // the crossover has settled before the visible part.
            let search = analysis::trigger_search(sr, p.span);
            let pad = (0.05 * sr).max(6.0 * sr / p.crossover.low_hz as f64);
            let from = (pos - p.span - search - pad).floor() as i64 - 4;
            let to = (pos + pad).ceil() as i64 + 4;
            let [low, mid, high] = analysis::split_bands(track, from, to, p.crossover);
            match p.band {
                Band::Stack => {
                    let start = analysis::sweep_start(&low, sr, pos, p.span, trig);
                    for i in 0..p.points {
                        let t = start + i as f64 * step;
                        for band in [&high, &mid, &low] {
                            let (l, r) = analysis::sample_at(band, t);
                            self.raw.push((l + r) * 0.5);
                        }
                    }
                }
                Band::Full => {
                    // Shown whole, the sweep starting on the low band's
                    // crossing.
                    let start = analysis::sweep_start(&low, sr, pos, p.span, trig);
                    self.sweep_stereo(track, start, step, p);
                }
                _ => {
                    let src = match p.band {
                        Band::Low => &low,
                        Band::Mid => &mid,
                        _ => &high,
                    };
                    let by = if p.trigger == Trigger::Low { &low } else { src };
                    let start = analysis::sweep_start(by, sr, pos, p.span, trig);
                    self.sweep_stereo(src, start, step, p);
                }
            }
        }

        if fresh {
            self.avg.clone_from(&self.raw);
            self.lo.clone_from(&self.raw);
            self.hi.clone_from(&self.raw);
            self.sweeps = 0;
            self.key = Some(key);
        }
        self.sweeps = self.sweeps.saturating_add(1);

        // Average: a true cumulative mean until `depth` sweeps have been
        // seen, then an exponential running mean with the same time constant.
        let a = 1.0 / self.sweeps.min(p.depth.max(1)) as f32;
        // Envelope: extremes are captured instantly and relax toward the
        // current sweep over roughly `depth` sweeps.
        let rel = 1.0 / p.depth.max(1) as f32;
        for i in 0..self.raw.len() {
            let x = self.raw[i];
            self.avg[i] += (x - self.avg[i]) * a;
            self.lo[i] = x.min(self.lo[i] + (x - self.lo[i]) * rel);
            self.hi[i] = x.max(self.hi[i] + (x - self.hi[i]) * rel);
        }
    }

    /// Two lanes from a stereo source (L/R or mid/side), or mid alone.
    fn sweep_stereo<S: Frames + ?Sized>(&mut self, src: &S, start: f64, step: f64, p: &ScopeParams) {
        for i in 0..p.points {
            let (l, r) = analysis::sample_at(src, start + i as f64 * step);
            match p.lanes {
                Lanes::LeftRight => self.raw.extend_from_slice(&[l, r]),
                Lanes::MidSide => self.raw.extend_from_slice(&[(l + r) * 0.5, (l - r) * 0.5]),
                Lanes::Mono => self.raw.push((l + r) * 0.5),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Heard, Mirrored};
    use crate::audio::Track;

    /// A rising sawtooth heard backwards is a falling one: mirrored, the
    /// scope draws falling ramps (in the order the sound was heard).
    #[test]
    fn reverse_is_drawn_as_heard() {
        let sr = 48000u32;
        // 100 Hz rising sawtooth, mono.
        let samples = (0..sr as usize).flat_map(|i| { let v = ((i % 480) as f32 / 480.0 - 0.5) * 0.8; [v, v] }).collect();
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let heard = Heard { track: &t, end: i64::MAX, rate: sr as f64, limit: f64::INFINITY, before: None, after: None };
        let p = ScopeParams {
            span: 960.0,
            points: 960,
            trigger: Trigger::Free,
            lanes: Lanes::MidSide,
            band: Band::Full,
            crossover: Crossover { low_hz: 246.0, high_hz: 2484.0 },
            acquisition: Acquisition::Sample,
            depth: 1,
        };
        // Count rising and falling steps of the mid lane.
        let slopes = |s: &Scope| {
            let mid: Vec<f32> = s.out.iter().step_by(2).map(|o| o[0]).collect();
            let up = mid.windows(2).filter(|w| w[1] > w[0]).count();
            (up, mid.len() - 1 - up)
        };
        let mut fwd = Scope::default();
        fwd.update(&heard, 24000.0, &p);
        let pivot = 24000;
        let m = Mirrored { src: &heard, pivot };
        let mut back = Scope::default();
        back.update(&m, 2.0 * pivot as f64 - 24000.0, &p);
        let ((fu, fd), (bu, bd)) = (slopes(&fwd), slopes(&back));
        println!("forwards: {fu} up / {fd} down; backwards: {bu} up / {bd} down");
        assert!(fu > 10 * fd && bd > 10 * bu);
    }

    /// Triggered on the low band, the bass holds the frame: a 60 Hz sine
    /// under louder, unrelated upper tones starts every sweep at nearly the
    /// same bass phase (rising through zero), with the full mix shown;
    /// triggered on the trace, the upper tones' crossings pull the start
    /// around.
    #[test]
    fn low_trigger_locks_to_the_bass() {
        let sr = 48000u32;
        let w = |f: f64, i: usize| (2.0 * std::f64::consts::PI * f * i as f64 / sr as f64).sin();
        let samples = (0..sr as usize)
            .flat_map(|i| {
                let v = (0.3 * w(60.0, i) + 0.3 * w(731.0, i) + 0.25 * w(1173.0, i) + 0.2 * w(1619.0, i)) as f32;
                [v, v]
            })
            .collect();
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let heard = Heard { track: &t, end: i64::MAX, rate: sr as f64, limit: f64::INFINITY, before: None, after: None };
        // The 60 Hz phase at each sweep's start: the trace projected on one
        // period of sine and cosine.
        let spread = |trigger: Trigger| {
            let p = ScopeParams {
                span: 960.0,
                points: 961,
                trigger,
                lanes: Lanes::Mono,
                band: Band::Full,
                crossover: Crossover { low_hz: 246.0, high_hz: 2484.0 },
                acquisition: Acquisition::Sample,
                depth: 1,
            };
            let phases: Vec<f64> = (0..20)
                .map(|k| {
                    let mut s = Scope::default();
                    s.update(&heard, 20000.0 + k as f64 * 137.3, &p);
                    let (mut si, mut co) = (0.0, 0.0);
                    for (i, o) in s.out.iter().take(800).enumerate() {
                        let a = 2.0 * std::f64::consts::PI * i as f64 / 800.0;
                        si += o[0] as f64 * a.sin();
                        co += o[0] as f64 * a.cos();
                    }
                    co.atan2(si)
                })
                .collect();
            // Circular spread: how far the phases stray from their mean.
            let (ms, mc) = phases.iter().fold((0.0, 0.0), |(s, c), p| (s + p.sin(), c + p.cos()));
            let mean = ms.atan2(mc);
            phases.iter().map(|p| (p - mean).sin().abs()).fold(0.0f64, f64::max)
        };
        let (low, trace) = (spread(Trigger::Low), spread(Trigger::Trace));
        println!("60 Hz phase spread: low {low:.3}, trace {trace:.3}");
        assert!(low < 0.1, "locked to the bass: {low}");
        assert!(trace > 0.3, "the loud tone pulls the trace trigger around: {trace}");
    }

    /// Mono: one lane, the mid signal.
    #[test]
    fn mono_is_one_mid_lane() {
        let sr = 48000u32;
        let samples = (0..sr as usize).flat_map(|i| { let v = (i as f32 * 0.01).sin() * 0.5; [v, -v * 0.5] }).collect();
        let t = Track { name: "t".into(), sample_rate: sr, samples, info: Default::default() };
        let heard = Heard { track: &t, end: i64::MAX, rate: sr as f64, limit: f64::INFINITY, before: None, after: None };
        let p = ScopeParams {
            span: 960.0,
            points: 256,
            trigger: Trigger::Free,
            lanes: Lanes::Mono,
            band: Band::Full,
            crossover: Crossover { low_hz: 246.0, high_hz: 2484.0 },
            acquisition: Acquisition::Sample,
            depth: 1,
        };
        let mut s = Scope::default();
        s.update(&heard, 24000.0, &p);
        assert_eq!(s.lanes(), 1);
        assert_eq!(s.out.len(), 256);
        // The last point is the frame at 24000: mid = (v - v/2) / 2 = v / 4.
        let v = (24000.0f32 * 0.01).sin() * 0.5;
        assert!((s.out[255][0] - v / 4.0).abs() < 1e-3, "{} vs {}", s.out[255][0], v / 4.0);
    }
}

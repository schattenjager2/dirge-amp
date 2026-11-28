//! Waveform scope acquisition: turns successive sweeps into what the panel
//! draws, the way a digital storage scope's acquisition modes do.

use crate::analysis;
use crate::audio::Track;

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
}

pub struct ScopeParams {
    pub span: f64,
    pub points: usize,
    pub trigger: bool,
    pub lanes: Lanes,
    pub acquisition: Acquisition,
    /// Number of sweeps the average / envelope remembers.
    pub depth: u32,
}

#[derive(Default)]
pub struct Scope {
    raw: Vec<[f32; 2]>,
    avg: Vec<[f32; 2]>,
    lo: Vec<[f32; 2]>,
    hi: Vec<[f32; 2]>,
    /// Per point and lane (index = point * 2 + lane): (trace, low, high, 0).
    pub out: Vec<[f32; 4]>,
    sweeps: u32,
    /// Settings the accumulated state belongs to; a change starts fresh.
    key: Option<(usize, Lanes, u64)>,
    last_pos: f64,
}

impl Scope {
    pub fn reset(&mut self) {
        self.key = None;
    }

    pub fn update(&mut self, track: &Track, pos: f64, p: &ScopeParams) {
        let key = (p.points, p.lanes, p.span.to_bits());
        let jumped = pos < self.last_pos || pos - self.last_pos > 0.25 * track.sample_rate as f64;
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
            for c in 0..2 {
                let trace = match p.acquisition {
                    Acquisition::Average => self.avg[i][c],
                    _ => self.raw[i][c],
                };
                self.out.push([trace, self.lo[i][c], self.hi[i][c], 0.0]);
            }
        }
    }

    fn acquire(&mut self, track: &Track, pos: f64, p: &ScopeParams, key: (usize, Lanes, u64), fresh: bool) {
        analysis::scope(track, pos, p.span, p.points, p.trigger, &mut self.raw);
        if p.lanes == Lanes::MidSide {
            for v in &mut self.raw {
                *v = [(v[0] + v[1]) * 0.5, (v[0] - v[1]) * 0.5];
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
            for c in 0..2 {
                let x = self.raw[i][c];
                self.avg[i][c] += (x - self.avg[i][c]) * a;
                self.lo[i][c] = x.min(self.lo[i][c] + (x - self.lo[i][c]) * rel);
                self.hi[i][c] = x.max(self.hi[i][c] + (x - self.hi[i][c]) * rel);
            }
        }

    }
}

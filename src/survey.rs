//! The tape survey: every track on the tape, decoded and measured in the
//! background once, so the overview can run on across the splices (the
//! next track's head is already printed as it comes up to the needle) and
//! the tape can be level-matched as one programme.
//!
//! Workers take the unmeasured track nearest the one playing (ahead before
//! behind), so a long tape's neighbours are ready first, and a jump moves
//! the survey's attention with it. Each track's analysis is published in
//! two stages: the envelope and loudness, then the band split.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::analysis::Crossover;
use crate::audio;
use crate::meters::FileLoudness;

/// What the survey knows about one track.
#[derive(Clone)]
pub enum Slot {
    /// Not measured yet.
    Pending,
    /// Measured: its length (frames at `rate`) and analysis (bands once
    /// they're in).
    Ready { frames: u64, rate: u32, loud: Arc<FileLoudness> },
    /// Wouldn't decode.
    Failed,
}

struct Shared {
    slots: Mutex<Vec<Slot>>,
    /// Whether a worker has taken each track.
    taken: Mutex<Vec<bool>>,
    /// The track playing: work spreads out from here.
    focus: AtomicUsize,
    stop: AtomicBool,
    /// Workers decoding or measuring a track right now.
    working: AtomicUsize,
}

pub struct Survey {
    shared: Arc<Shared>,
}

/// Worker threads (the playing track's own analysis runs alongside).
const WORKERS: usize = 3;

impl Survey {
    pub fn start(paths: Vec<PathBuf>, focus: usize, xo: Crossover) -> Self {
        let n = paths.len();
        let shared = Arc::new(Shared {
            slots: Mutex::new(vec![Slot::Pending; n]),
            taken: Mutex::new(vec![false; n]),
            focus: AtomicUsize::new(focus),
            stop: AtomicBool::new(false),
            working: AtomicUsize::new(0),
        });
        let paths = Arc::new(paths);
        for _ in 0..WORKERS.min(n) {
            let (sh, paths) = (shared.clone(), paths.clone());
            std::thread::spawn(move || {
                while let Some(i) = next_job(&sh) {
                    sh.working.fetch_add(1, Ordering::Relaxed);
                    let _done = Done(&sh.working);
                    let slot = match audio::decode(&paths[i]) {
                        Ok(t) => {
                            let (frames, rate) = (t.frames() as u64, t.sample_rate);
                            let mut loud = FileLoudness::analyze(&t);
                            sh.slots.lock().unwrap()[i] = Slot::Ready { frames, rate, loud: Arc::new(loud.clone()) };
                            if sh.stop.load(Ordering::Relaxed) {
                                return;
                            }
                            loud.compute_bands(&t, xo, |_| {});
                            Slot::Ready { frames, rate, loud: Arc::new(loud) }
                        }
                        Err(_) => Slot::Failed,
                    };
                    sh.slots.lock().unwrap()[i] = slot;
                }
            });
        }
        Self { shared }
    }

    /// Workers busy with a track now (each holds that track decoded while
    /// it measures it).
    pub fn working(&self) -> usize {
        self.shared.working.load(Ordering::Relaxed)
    }

    /// The track now playing: the survey works outward from it.
    pub fn focus(&self, i: usize) {
        self.shared.focus.store(i, Ordering::Relaxed);
    }

    pub fn get(&self, i: usize) -> Slot {
        self.shared.slots.lock().unwrap().get(i).cloned().unwrap_or(Slot::Failed)
    }

    /// (measured, failed, tracks), and the heap memory the measurements
    /// hold (each analysis counted once; bytes).
    pub fn progress(&self) -> (usize, usize, usize, u64) {
        let slots = self.shared.slots.lock().unwrap();
        let mut ready = 0;
        let mut failed = 0;
        let mut bytes = 0;
        for s in slots.iter() {
            match s {
                Slot::Ready { loud, .. } => {
                    ready += 1;
                    bytes += loud.heap_bytes();
                }
                Slot::Failed => failed += 1,
                Slot::Pending => {}
            }
        }
        (ready, failed, slots.len(), bytes)
    }

    /// The analyses the survey holds, to count each once with the others.
    pub fn analyses(&self) -> Vec<Arc<FileLoudness>> {
        self.shared.slots.lock().unwrap().iter().filter_map(|s| match s {
            Slot::Ready { loud, .. } => Some(loud.clone()),
            _ => None,
        }).collect()
    }

    /// Every track's (gating blocks, true peak) once all are measured (None
    /// inside: some track wouldn't decode); None while any is pending.
    pub fn gating(&self) -> Option<Option<Vec<(Vec<f64>, f64)>>> {
        let slots = self.shared.slots.lock().unwrap();
        let mut out = Vec::with_capacity(slots.len());
        for s in slots.iter() {
            match s {
                Slot::Pending => return None,
                Slot::Failed => return Some(None),
                Slot::Ready { loud, .. } => out.push((loud.gate_blocks.clone(), loud.true_peak_db)),
            }
        }
        Some(Some(out))
    }
}

/// Counts a worker's job done however it ends (an early return on stop).
struct Done<'a>(&'a AtomicUsize);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for Survey {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// The untaken track nearest the focus (ahead first), marked taken.
fn next_job(sh: &Shared) -> Option<usize> {
    if sh.stop.load(Ordering::Relaxed) {
        return None;
    }
    let mut taken = sh.taken.lock().unwrap();
    let n = taken.len();
    let f = sh.focus.load(Ordering::Relaxed).min(n.saturating_sub(1));
    let i = (0..2 * n).find_map(|d| {
        // f, f+1, f-1, f+2, f-2, ...
        let i = if d % 2 == 0 { f as i64 - (d / 2) as i64 } else { f as i64 + (d / 2 + 1) as i64 };
        (i >= 0 && (i as usize) < n && !taken[i as usize]).then_some(i as usize)
    })?;
    taken[i] = true;
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_outward_from_the_focus() {
        let sh = Shared {
            slots: Mutex::new(vec![Slot::Pending; 6]),
            taken: Mutex::new(vec![false; 6]),
            focus: AtomicUsize::new(2),
            stop: AtomicBool::new(false),
            working: AtomicUsize::new(0),
        };
        let order: Vec<usize> = std::iter::from_fn(|| next_job(&sh)).collect();
        assert_eq!(order, vec![2, 3, 1, 4, 0, 5]);
    }
}

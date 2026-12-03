//! The lamp test's worm: a path through every lamp of the dot matrix,
//! stepping lamp to neighbouring lamp and never crossing itself, drawn
//! afresh each round, so no two are alike. (The other paths are fixed
//! patterns, worked out in the shader; this one is made here and handed
//! over as a table.)
//!
//! Made by tracing a maze: carve a random maze on the matrix at half
//! resolution, then follow its walls round, a hand on the wall, which
//! passes every lamp once and comes back where it began; cut that loop
//! anywhere and it's the worm, diving down each corridor and back. (A
//! random walk's rewiring ("backbiting") was tried first: on a matrix this
//! long and thin it only shuffles the path locally, and the worm crept
//! across like the stitch.)

/// A small fast generator (SplitMix64), seeded.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// The worm through a `w` x `h` matrix for `seed`: each lamp's step along
/// it (index y * w + x), 0 to w * h - 1. (A matrix it can't be traced on,
/// odd in width or under 3 rows, gets the stitch.)
pub fn worm(w: usize, h: usize, seed: u64) -> Vec<u32> {
    let order = traced(w, h, &mut Rng(seed)).unwrap_or_else(|| stitch(w, h));
    let mut steps = vec![0u32; w * h];
    for (k, &l) in order.iter().enumerate() {
        steps[l] = k as u32;
    }
    steps
}

/// A maze carved on the matrix at half resolution (each cell 2 x 2
/// lamps; a random depth-first carve, so long winding corridors), and the
/// loop round its walls, which passes every lamp of the cells once. An odd
/// last row is taken in two lamps at a time: the loop always runs along the
/// bottom of the bottom cells, and each such step dips down through the two
/// lamps below. Cut at a random place, the loop is the worm.
fn traced(w: usize, h: usize, rng: &mut Rng) -> Option<Vec<usize>> {
    if w < 2 || w % 2 == 1 || h < 2 {
        return None;
    }
    let (cw, ch) = (w / 2, h / 2);
    // The maze: depth-first, from a random cell.
    let mut seen = vec![false; cw * ch];
    let mut tree = Vec::with_capacity(cw * ch);
    let start = rng.below(cw * ch);
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(&c) = stack.last() {
        let (x, y) = (c % cw, c / cw);
        let mut nb = [0usize; 4];
        let mut k = 0;
        if x > 0 && !seen[c - 1] { nb[k] = c - 1; k += 1; }
        if x + 1 < cw && !seen[c + 1] { nb[k] = c + 1; k += 1; }
        if y > 0 && !seen[c - cw] { nb[k] = c - cw; k += 1; }
        if y + 1 < ch && !seen[c + cw] { nb[k] = c + cw; k += 1; }
        if k == 0 {
            stack.pop();
            continue;
        }
        let n = nb[rng.below(k)];
        seen[n] = true;
        tree.push((c.min(n), c.max(n)));
        stack.push(n);
    }
    // The loop as each lamp's two neighbours along it: every cell's square
    // of four lamps, joined to its neighbour across each corridor.
    let mut link = vec![[usize::MAX; 2]; w * h];
    let lamp = |x: usize, y: usize| y * w + x;
    let add = |link: &mut Vec<[usize; 2]>, a: usize, b: usize| {
        for (p, q) in [(a, b), (b, a)] {
            let s = if link[p][0] == usize::MAX { 0 } else { 1 };
            link[p][s] = q;
        }
    };
    let cut = |link: &mut Vec<[usize; 2]>, a: usize, b: usize| {
        for (p, q) in [(a, b), (b, a)] {
            let s = if link[p][0] == q { 0 } else { 1 };
            link[p][s] = usize::MAX;
        }
    };
    for c in 0..cw * ch {
        let (x, y) = (2 * (c % cw), 2 * (c / cw));
        let sq = [lamp(x, y), lamp(x + 1, y), lamp(x + 1, y + 1), lamp(x, y + 1)];
        for i in 0..4 {
            add(&mut link, sq[i], sq[(i + 1) % 4]);
        }
    }
    for &(a, b) in &tree {
        let (ax, ay) = (2 * (a % cw), 2 * (a / cw));
        if b == a + 1 {
            // Across to the right: open the wall between.
            cut(&mut link, lamp(ax + 1, ay), lamp(ax + 1, ay + 1));
            cut(&mut link, lamp(ax + 2, ay), lamp(ax + 2, ay + 1));
            add(&mut link, lamp(ax + 1, ay), lamp(ax + 2, ay));
            add(&mut link, lamp(ax + 1, ay + 1), lamp(ax + 2, ay + 1));
        } else {
            // Down.
            cut(&mut link, lamp(ax, ay + 1), lamp(ax + 1, ay + 1));
            cut(&mut link, lamp(ax, ay + 2), lamp(ax + 1, ay + 2));
            add(&mut link, lamp(ax, ay + 1), lamp(ax, ay + 2));
            add(&mut link, lamp(ax + 1, ay + 1), lamp(ax + 1, ay + 2));
        }
    }
    if h % 2 == 1 {
        // The last row, two lamps at a time, down from the bottom cells.
        let (y, z) = (h - 2, h - 1);
        for x in (0..w).step_by(2) {
            cut(&mut link, lamp(x, y), lamp(x + 1, y));
            add(&mut link, lamp(x, y), lamp(x, z));
            add(&mut link, lamp(x, z), lamp(x + 1, z));
            add(&mut link, lamp(x + 1, z), lamp(x + 1, y));
        }
    }
    // Round the loop from a random lamp, the way it goes from there.
    let first = rng.below(w * h);
    let mut order = Vec::with_capacity(w * h);
    let (mut prev, mut at) = (usize::MAX, first);
    loop {
        order.push(at);
        let next = if link[at][0] != prev { link[at][0] } else { link[at][1] };
        prev = at;
        at = next;
        if at == first || order.len() > w * h {
            break;
        }
    }
    (order.len() == w * h).then_some(order)
}

/// The stitch (overview.wgsl's path_strips with strips two wide), as the
/// lamps in order: no straight run longer than the matrix is tall.
fn stitch(w: usize, h: usize) -> Vec<usize> {
    let mut path = Vec::with_capacity(w * h);
    let mut s = 0;
    while s * 2 < w {
        let sw = 2.min(w - s * 2);
        for r in 0..h {
            let y = if s % 2 == 0 { r } else { h - 1 - r };
            for a in 0..sw {
                let x = s * 2 + if r % 2 == 0 { a } else { sw - 1 - a };
                path.push(y * w + x);
            }
        }
        s += 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every lamp once; every step to a neighbour.
    fn check(w: usize, h: usize, steps: &[u32]) {
        assert_eq!(steps.len(), w * h);
        let mut by_step = vec![usize::MAX; w * h];
        for (l, &s) in steps.iter().enumerate() {
            assert_eq!(by_step[s as usize], usize::MAX, "step {s} twice");
            by_step[s as usize] = l;
        }
        for p in by_step.windows(2) {
            let (a, b) = (p[0], p[1]);
            let (ax, ay, bx, by) = (a % w, a / w, b % w, b / w);
            assert_eq!(ax.abs_diff(bx) + ay.abs_diff(by), 1, "{w}x{h}: ({ax},{ay}) to ({bx},{by})");
        }
    }

    #[test]
    fn a_path_through_every_lamp() {
        for (w, h) in [(2, 5), (10, 5), (40, 9), (96, 15), (190, 15), (7, 1), (1, 7), (2, 1)] {
            for seed in 0..5 {
                check(w, h, &worm(w, h, seed));
            }
        }
    }

    #[test]
    fn each_seed_its_own_worm() {
        let a = worm(96, 15, 1);
        assert_eq!(a, worm(96, 15, 1));
        assert_ne!(a, worm(96, 15, 2));
        // Far from the stitch it started as, and no long straight runs.
        let mut st = vec![0u32; 96 * 15];
        for (k, &l) in stitch(96, 15).iter().enumerate() {
            st[l] = k as u32;
        }
        let same = (0..96 * 15).filter(|&l| a[l] == st[l]).count();
        assert!(same < 96 * 15 / 20, "{same} lamps where the stitch had them");
        let (run, _) = shape(96, &a);
        assert!(run <= 48, "longest run {run}");
    }

    /// The longest straight run (lamps) and the share of steps that turn.
    pub fn shape(w: usize, steps: &[u32]) -> (usize, f64) {
        let mut by = vec![0usize; steps.len()];
        for (l, &s) in steps.iter().enumerate() {
            by[s as usize] = l;
        }
        let d: Vec<(i64, i64)> = by.windows(2).map(|p| ((p[1] % w) as i64 - (p[0] % w) as i64, (p[1] / w) as i64 - (p[0] / w) as i64)).collect();
        let (mut run, mut best, mut turns) = (1, 1, 0);
        for p in d.windows(2) {
            if p[0] == p[1] { run += 1; best = best.max(run); } else { run = 1; turns += 1; }
        }
        (best + 1, turns as f64 / (d.len() - 1) as f64)
    }

    /// How far across the matrix (share of its width) the first tenth
    /// of the path reaches: the stitch creeps (a tenth); a worm wanders.
    fn reach(w: usize, steps: &[u32]) -> f64 {
        let n = steps.len();
        let xs: Vec<usize> = (0..w * (n / w)).filter(|&l| (steps[l] as usize) < n / 10).map(|l| l % w).collect();
        (xs.iter().max().unwrap() - xs.iter().min().unwrap()) as f64 / w as f64
    }

    #[test]
    #[ignore]
    fn wander() {
        for (w, h) in [(96, 15), (190, 15), (40, 9)] {
            let r: Vec<String> = (0..8).map(|s| format!("{:.2}", reach(w, &worm(w, h, s)))).collect();
            let sh: Vec<String> = (0..8).map(|s| format!("{}", shape(w, &worm(w, h, s)).0)).collect();
            println!("{w}x{h}: reach {} | longest run {}", r.join(" "), sh.join(" "));
        }
    }

    #[test]
    #[ignore]
    fn how_long() {
        let t = std::time::Instant::now();
        let w = worm(190, 15, 7);
        assert_eq!(w.len(), 2850);
        println!("190x15: {:.1} ms ({} lamps)", t.elapsed().as_secs_f64() * 1000.0, w.len());
    }
}

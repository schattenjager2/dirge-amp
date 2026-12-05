// Overview in the top margin, two modes.
//
// Bands (q.w = 1): three lanes, HIGH / MID / LOW top to bottom, like a
// multi-channel chart recorder. Each column is the loudest 10 ms RMS of
// that crossover band within its slice of track time, on a fixed dBFS
// scale (no per-track gain), drawn as a filled envelope rising from the
// lane's baseline with a crisp top edge.
//
// Dots: a dot-matrix amplitude envelope that
// scrolls past a fixed center playhead, like a DJ deck's waveform. Each
// column covers a fixed slice of track time; dots grow outward from the
// center line: dim out to the slice's peak level, bright out to its RMS level
// (as on the meter strip). The outermost dot of each is partially lit, so
// levels aren't rounded to whole dots. Played columns are fully lit,
// upcoming ones dimmer.
// (common.wgsl is prepended: Theme + stroke / wash / pan_color.)

struct OvU {
    rect: vec4<f32>,
    p: vec4<f32>, // x: visible columns, y: fraction past the current column, z: dot pitch, w: rows (odd)
    q: vec4<f32>, // x: line width, y: grid on, z: upcoming intensity, w: mode (0 dots, 1 band lanes, 2 metronome, 3 strobe, 4 waveform)
    r: vec4<f32>, // x: warm-up 0-1 (the display coming up when its data arrives); y: splices; z: the mark, in columns from the needle (w: set)
    s0: vec4<f32>, // splices between tracks, in columns from the needle (r.y of them)
    s1: vec4<f32>,
    e: vec4<f32>, // the tape's head (x, y: known) and tail (z, w: known), in columns from the needle
    w: vec4<f32>, // x: the lamp test's clock (s; on a cold deck), y: its level (0: none); z: a file held over the window (0-1); w: a drop's latch (the card's, 0-1)
    v: vec4<f32>, // x: the lamp test's shuffle (a whole number under 2^24); y: its path, fixed (0: shuffled); z: the tape's travel over this frame (columns, dots); w: the unlit dots, a fraction of the grid colour (dots, metronome, strobe)
    t: vec4<f32>, // the waveform's timing marks: x: where the track at the left edge started (columns from the needle; -1e9: the leader), y: seconds a column, z: short tick, w: long tick (s)
    x: vec4<f32>, // the waveform's colour: the bands' weights (low, mid, high; amplitude) before they mix
};
@group(0) @binding(0) var<uniform> u: OvU;
// Columns from (current - visible/2 - 1): (RMS, peak, stereo position, has audio).
@group(0) @binding(1) var<storage, read> cols: array<vec4<f32>>;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

// A file held over the window lights the tape's two homes, the card and this
// strip: every lamp warms a little, the driver readying the matrix for a
// tape. A drop's latch blinks every lamp with the card's frame, on the
// card's own value (lit, dark, lit, fall), so the two can't drift apart.
const HOVER_WARM: f32 = 0.06;
const LATCH_LIT: f32 = 0.85;   // the card frame's own level (a line, as the band baselines are)
const LATCH_LAMPS: f32 = 0.45; // a whole matrix of lamps: as loud to the eye as that hairline
// The lanes and the waveform have no lamps to light: their panels light
// evenly instead, to make the strip as bright at the flash as the lit
// matrix makes it (measured on the screen, the strip's mean, with a track
// in), so a drop (and a splice going by in a wind) lands as hard in every
// mode.
const LATCH_PANEL: f32 = 0.088;
// A file held over the window warms their panels the same way, to match
// the matrix's lamps warming (HOVER_WARM), measured alike.
const HOVER_PANEL: f32 = 0.016;

// The lamp test, while the deck stands empty: the test program a dot
// display's driver runs to show every lamp works, and that the deck is on
// and waiting for a tape. One lamp at a time (as a driver lights them, to
// find a dead one and keep within its current), stepping lamp to
// neighbouring lamp along a path through the whole matrix, then turning at
// the last lamp and walking the same path back; a rest dark; then the next
// path: rows (along the top, back along the next, on down),
// diagonals (the zigzag a JPEG block is scanned in: slanting strokes between
// the top and bottom edges, working across), a spiral (in, ring by ring, to
// the middle), columns (down one, up the next, across), a meander and a
// stitch (see path_strips), shuffled: each round plays all six in a fresh
// order, never the same one twice running. (A seventh, the worm (path_worm,
// path 6), is shelved: out of the shuffle, kept, and still played when held
// for testing.)
// Every path has every lamp on it once, so every pattern takes the same time.
const WALK_ROW_S: f32 = 1.2;    // one row's walk, whatever its length
const WALK_REST_S: f32 = 1.4;   // dark between passes, at the top
const WALK_GLOW_S: f32 = 0.010; // a lamp's cooling once the scan moves on (to 1/e)
const WALK_EYE_S: f32 = 0.0167; // the eye's integration: a fast lamp is seen as a streak
const WALK_LEVEL: f32 = 0.8;

// A lamp's light, summed from when it came on until `x` s later: on for `on`
// s, then cooling.
fn walk_light(x: f32, on: f32) -> f32 {
    if (x <= 0.0) {
        return 0.0;
    }
    if (x < on) {
        return x;
    }
    return on + WALK_GLOW_S * (1.0 - exp(-(x - on) / WALK_GLOW_S));
}

// How lit a lamp looks `since` s after the scan reached it: its light over
// the eye's last moment, against a lamp seen fully on.
fn walk_seen(since: f32, on: f32) -> f32 {
    if (since <= 0.0 || since > WALK_EYE_S + on + 8.0 * WALK_GLOW_S) {
        return 0.0;
    }
    return (walk_light(since, on) - walk_light(since - WALK_EYE_S, on)) / walk_light(WALK_EYE_S, on);
}

// The metronome's and strobe's strips run their own test at power-on, with
// the matrix's: one lamp along the strip and back, once, quickly; then they
// stand dark and leave the idling to the matrix.
const STRIP_S: f32 = 0.45; // across the strip, each way

fn strip_walk(i: i32, n: i32) -> f32 {
    let t = u.w.x;
    if (u.w.y <= 0.0 || t <= 0.0 || t > 2.0 * STRIP_S + 0.2) {
        return 0.0;
    }
    let on = STRIP_S / f32(n);
    let there = walk_seen(t - f32(i) * on, on);
    let back = walk_seen(t - STRIP_S - f32(n - 1 - i) * on, on);
    return WALK_LEVEL * u.w.y * min(there + back, 1.0);
}

// Where lamp (x, y) of a w x h matrix comes on each path: its step.

// Rows: left to right along the top, back along the next, and so on down.
fn path_rows(x: i32, y: i32, w: i32, h: i32) -> i32 {
    return y * w + select(w - 1 - x, x, y % 2 == 0);
}

// Columns: down the first, up the next, and so on across.
fn path_columns(x: i32, y: i32, w: i32, h: i32) -> i32 {
    return x * h + select(h - 1 - y, y, x % 2 == 0);
}

// Diagonals: along each diagonal (x + y the same) in turn, up and to the
// right, then down and to the left, each starting where the last ended (a
// step along the edge).
fn path_diagonals(x: i32, y: i32, w: i32, h: i32) -> i32 {
    let d = x + y;
    let a = min(w, h);
    let b = max(w, h);
    let n = w + h - 1;
    // The lamps on the diagonals before this one.
    var before: i32;
    if (d <= a) {
        before = d * (d + 1) / 2;
    } else if (d <= b) {
        before = a * (a + 1) / 2 + (d - a) * a;
    } else {
        before = a * (a + 1) / 2 + (b - a) * a + (n - b) * (n - b + 1) / 2 - (n - d) * (n - d + 1) / 2;
    }
    let x0 = max(0, d - (h - 1));
    let len = min(d, w - 1) - x0 + 1;
    let along = x - x0;
    return before + select(len - 1 - along, along, d % 2 == 0);
}

// Spiral: round the outer ring clockwise from the top left, then each ring
// inside it, to the middle.
fn path_spiral(x: i32, y: i32, w: i32, h: i32) -> i32 {
    let r = min(min(x, y), min(w - 1 - x, h - 1 - y));
    let before = w * h - (w - 2 * r) * (h - 2 * r);
    let rw = w - 2 * r;
    let rh = h - 2 * r;
    let lx = x - r;
    let ly = y - r;
    var at: i32;
    if (rh == 1) {
        at = lx;
    } else if (rw == 1) {
        at = ly;
    } else if (ly == 0) {
        at = lx;
    } else if (lx == rw - 1) {
        at = (rw - 1) + ly;
    } else if (ly == rh - 1) {
        at = (rw - 1) + (rh - 1) + (rw - 1 - lx);
    } else {
        at = 2 * (rw - 1) + (rh - 1) + (rh - 1 - ly);
    }
    return before + at;
}

// Bands: the matrix cut into strips `k` lamps wide (the last one what's
// left), the lamp snaking along each strip's rows in turn, down the first
// strip, up the next, and so on across. With an odd number of rows each
// strip ends in the corner the next one starts beside. Meander: square
// strips (as wide as the matrix is tall), a fret drawn across the display.
// Stitch: strips two lamps wide, a tight zigzag down and up, like a sewing
// machine working across.
fn path_strips(x: i32, y: i32, w: i32, h: i32, k: i32) -> i32 {
    let s = x / k;
    let sw = min(k, w - s * k);
    let sx = x - s * k;
    // The row's place along this strip: from the top going down, from the
    // bottom going up.
    let r = select(h - 1 - y, y, s % 2 == 0);
    let along = select(sw - 1 - sx, sx, r % 2 == 0);
    return s * k * h + r * sw + along;
}

// The worm: a path made in lamp.rs, different every round, handed over in
// the data buffer past the columns: two slots (this round's and the next
// one's), each a header (columns, rows, round) and the lamps' steps.
const WORM_AT: i32 = 8326;      // the slots' start, in vec4s (2 * (WAVE_COLS + 3 + 2 * WAVE_MARGIN))
const WORM_SLOT: i32 = 2049;    // a slot: the header, then WORM_MAX / 4
fn path_worm(x: i32, y: i32, w: i32, h: i32, round: i32) -> i32 {
    let base = WORM_AT + (round % 2) * WORM_SLOT;
    let head = cols[base];
    if (i32(head.x) != w || i32(head.y) != h || i32(head.z) != round) {
        // Not made yet (a moment after a resize): the meander instead.
        return path_strips(x, y, w, h, h);
    }
    let i = y * w + x;
    return i32(cols[base + 1 + i / 4][i % 4]);
}

// The paths shuffled (the worm, path 6, isn't one of them: see above).
const PATHS: i32 = 6;

fn lamp_hash(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

// Round `r`'s order of the paths: a shuffle drawn from the seed (fresh
// bits for each draw).
fn lamp_round(r: i32) -> array<i32, 6> {
    var order = array<i32, 6>(0, 1, 2, 3, 4, 5);
    var h = lamp_hash(u32(r) ^ lamp_hash(u32(u.v.x)));
    for (var i = PATHS - 1; i > 0; i--) {
        h = lamp_hash(h);
        let k = i32(h % u32(i + 1));
        let t = order[i];
        order[i] = order[k];
        order[k] = t;
    }
    return order;
}

// The path for cycle `n`: every one in each round, and not the one just
// played (a round opening on the last one's last swaps its first two; the
// last place is never moved, so each round's ending is its own).
fn lamp_pattern(n: i32) -> i32 {
    let r = n / PATHS;
    var order = lamp_round(r);
    if (r > 0 && order[0] == lamp_round(r - 1)[PATHS - 1]) {
        let t = order[0];
        order[0] = order[1];
        order[1] = t;
    }
    return order[n % PATHS];
}

// The lamp at (`col`, `row`) of `cols` x `rows`: reached once on the way
// out along this cycle's path and once on the way back (at the far end the
// two visits meet, and the last lamp holds on through the turn).
fn walk(col: i32, row: i32, cols: i32, rows: i32) -> f32 {
    let on = WALK_ROW_S / f32(cols);
    let sweep = WALK_ROW_S * f32(rows);
    let cycle = 2.0 * sweep + WALK_REST_S;
    let t = u.w.x % cycle;
    var step: i32;
    let n = i32(floor(u.w.x / cycle));
    // (v.y: a path held, for testing.)
    switch (select(lamp_pattern(n), i32(u.v.y) - 1, u.v.y > 0.5)) {
        case 1: { step = path_diagonals(col, row, cols, rows); }
        case 2: { step = path_spiral(col, row, cols, rows); }
        case 3: { step = path_columns(col, row, cols, rows); }
        case 4: { step = path_strips(col, row, cols, rows, rows); }
        case 5: { step = path_strips(col, row, cols, rows, 2); }
        case 6: { step = path_worm(col, row, cols, rows, n / PATHS); }
        default: { step = path_rows(col, row, cols, rows); }
    }
    let k = f32(step);
    let down = walk_seen(t - k * on, on);
    let up = walk_seen(t - sweep - (f32(rows * cols) - 1.0 - k) * on, on);
    return WALK_LEVEL * u.w.y * min(down + up, 1.0);
}

// Splices between the tape's tracks: a hairline each, full height, a
// shade under the playhead, where one file ends and the next begins.
fn splices(px: vec2<f32>) -> f32 {
    let xc = u.rect.x + u.rect.z * 0.5;
    let k = i32(u.r.y);
    var c = 0.0;
    for (var j = 0; j < 8; j++) {
        if (j >= k) {
            break;
        }
        let s = select(u.s1[j - 4], u.s0[j], j < 4);
        c = max(c, cov(px.x - (xc + s * u.p.z), u.q.x * 0.5));
    }
    return c * 0.2;
}

// The mark (the listener's own, not the tape's): a small notch at the top
// and bottom edges, pointing in, like the index on a tape counter, so it
// never reads as a splice.
fn mark(px: vec2<f32>) -> f32 {
    if (u.r.w < 0.5) {
        return 0.0;
    }
    let r = u.rect;
    let x = r.x + r.z * 0.5 + u.r.z * u.p.z;
    let h = max(u.p.z * 1.2, 4.0 * u.q.x);
    let dx = abs(px.x - x);
    // Depth into the panel from the nearer edge.
    let d = min(px.y - r.y, r.y + r.w - px.y);
    if (d < 0.0 || d > h) {
        return 0.0;
    }
    let hw = 0.6 * h * (1.0 - d / h);
    return clamp(hw - dx + 0.5, 0.0, 1.0) * 0.6;
}

// The tape's ends, where leader meets the programme: double bars, as at
// the end of a score. The thin line is on the splice itself; the thick one
// stands out in the leader (tail: thin then thick, the final barline; head:
// mirrored, thick then thin), so either end reads at a glance. A shade
// over a splice: the programme's edge, not a join inside it.
fn ends(px: vec2<f32>) -> f32 {
    let xc = u.rect.x + u.rect.z * 0.5;
    let lw = u.q.x;
    let gap = 2.5 * lw;
    let thick = 3.0 * lw;
    var c = 0.0;
    // side: -1 head (leader to the left), +1 tail (leader to the right).
    for (var k = 0; k < 2; k++) {
        let known = select(u.e.w, u.e.y, k == 0);
        if (known < 0.5) {
            continue;
        }
        let side = select(1.0, -1.0, k == 0);
        let x = xc + select(u.e.z, u.e.x, k == 0) * u.p.z;
        c = max(c, cov(px.x - x, lw * 0.5));
        c = max(c, cov(px.x - (x + side * (gap + thick * 0.5)), thick * 0.5));
    }
    return c * 0.28;
}

fn band_color(b: i32) -> vec3<f32> {
    if (b == 0) {
        return theme.band_lo.rgb;
    }
    if (b == 1) {
        return theme.band_mid.rgb;
    }
    return theme.band_hi.rgb;
}

// Band b's level at column `rel` (relative to the current column).
fn band_at(rel: i32, b: i32) -> f32 {
    let n = i32(u.p.x);
    let i = rel + n / 2 + 1;
    if (i < 0 || i >= n + 3) {
        return 0.0;
    }
    let v = cols[i];
    if (v.w < 0.5) {
        return 0.0;
    }
    return v[b];
}

fn band_lanes(px: vec2<f32>) -> vec4<f32> {
    let r = u.rect;
    let pitch = u.p.z;
    let gap = u.p.w;
    let lw = u.q.x;
    let xc = r.x + r.z * 0.5;
    let lane = (r.w - 2.0 * gap) / 3.0;
    let ly = px.y - r.y;
    let k = i32(floor(ly / (lane + gap)));
    let within = ly - f32(k) * (lane + gap);

    var col = theme.bg.rgb;
    var drawn = false;
    if (k >= 0 && k <= 2 && within <= lane) {
        let b = 2 - k; // lanes top to bottom: high, mid, low
        let tint = band_color(b);
        let base = r.y + f32(k) * (lane + gap) + lane;
        if (u.q.y > 0.5) {
            // Baseline and the half-scale (-18 dB) line.
            col = stroke(col, cov(px.y - base + lw * 0.5, lw * 0.5) * 0.18, theme.grid.rgb);
            col = stroke(col, cov(px.y - (base - lane * 0.5), lw * 0.35) * 0.07, theme.grid.rgb);
            drawn = true;
        }
        // A file held over the window, a drop's latch: the baselines
        // answer, as the card's frame does (its ink and levels).
        let held = max(0.7 * u.w.z, LATCH_LIT * u.w.w);
        if (held > 0.0) {
            let ink = mix(theme.grid.rgb, theme.trace.rgb, u.w.w);
            col = stroke(col, cov(px.y - base + lw * 0.5, lw * 0.5) * held, ink);
            drawn = true;
        }
        // Level between column centers, linearly interpolated.
        let x = (px.x - xc) / pitch + u.p.y - 0.5;
        let i0 = floor(x);
        let v = mix(band_at(i32(i0), b), band_at(i32(i0) + 1, b), x - i0);
        if (v > 0.0) {
            let top = base - v * lane;
            let inten = select(u.q.z, 1.0, px.x < xc) * u.r.x;
            let fill = clamp(px.y - top + 0.5, 0.0, 1.0);
            col = wash(col, fill * 0.30 * inten, tint);
            col = stroke(col, cov(px.y - top, lw * 0.5) * inten, tint);
            drawn = true;
        }
        let lit = max(HOVER_PANEL * u.w.z, LATCH_PANEL * u.w.w);
        if (lit > 0.0) {
            col = stroke(col, lit, theme.trace.rgb);
            drawn = true;
        }
    }
    let sp = splices(px);
    if (sp > 0.0) {
        col = stroke(col, sp, theme.grid.rgb);
        drawn = true;
    }
    let en = ends(px);
    if (en > 0.0) {
        col = stroke(col, en, theme.grid.rgb);
        drawn = true;
    }
    let mk = mark(px);
    if (mk > 0.0) {
        col = stroke(col, mk, theme.grid.rgb);
        drawn = true;
    }
    // Playhead.
    let ph = cov(px.x - xc, lw * 0.5) * 0.45;
    if (ph > 0.0) {
        col = stroke(col, ph, theme.grid.rgb);
        drawn = true;
    }
    if (!drawn) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(col, 1.0);
}

// Waveform (q.w = 4): the tape's sound as a waveform, one column a canvas
// pixel, each column exactly the stretch of tape under it (meters.rs,
// wave_columns): the left channel up from the centre line, the right down;
// its sample peak the outer edge, dimmer, and its RMS the body, in full;
// linear, full height at full scale, no per-track gain (a brickwalled
// master is a slab, as it is). Coloured by the column's balance of the
// three bands (the lanes' crossover), against music's usual balance: each
// band's share of the column's energy, weighted by that (u.x), mixes the
// theme's band colours, brought up to full brightness (a quiet column is
// shorter, not muddier). Columns are hard-edged: a
// pixel takes the one or two it covers, by how much of each, so nothing is
// interpolated and nothing shimmers as the tape scrolls.
const WAVE_PEAK: f32 = 0.40; // the peak's edge, against the body's light
// The columns past the ones in view, each end, for the travel (render.rs).
const WAVE_MARGIN: i32 = 32;
// The share of the frame's travel the waveform is spread over.
const WAVE_SHUTTER: f32 = 0.35;

// Column `rel` (from the current one) at height px.y: its colour, and how
// lit (a).
fn wave_at(rel: i32, y: f32, xcol: f32) -> vec4<f32> {
    let n = i32(u.p.x);
    let i = rel + n / 2 + 1 + WAVE_MARGIN;
    if (i < 0 || i >= n + 3 + 2 * WAVE_MARGIN) {
        return vec4<f32>(0.0);
    }
    let a = cols[2 * i];
    let b = cols[2 * i + 1];
    if (b.w < 0.5) {
        return vec4<f32>(0.0);
    }
    let r = u.rect;
    let yc = r.y + r.w * 0.5;
    let half = r.w * 0.5 - u.q.x;
    let up = y < yc;
    let pk = select(a.y, a.x, up) * half;
    let rm = select(a.w, a.z, up) * half;
    let dy = abs(y - yc);
    let lit = max(clamp(rm - dy + 0.5, 0.0, 1.0), clamp(pk - dy + 0.5, 0.0, 1.0) * WAVE_PEAK);
    if (lit <= 0.0) {
        return vec4<f32>(0.0);
    }
    // Each band's energy, weighted against music's usual balance (u.x),
    // mixes the band colours: a column leans to a band where it's louder
    // than music usually is there (hats to the high colour, kicks to the
    // low), and mixes to neutral at the usual balance.
    let e = (b.xyz * u.x.xyz) * (b.xyz * u.x.xyz);
    let sum = e.x + e.y + e.z;
    var tint = theme.trace.rgb;
    if (sum > 0.0) {
        let c = (e.x * band_color(0) + e.y * band_color(1) + e.z * band_color(2)) / sum;
        let bright = max(max(c.r, c.g), max(c.b, 1e-6));
        let want = max(max(band_color(0), band_color(1)), band_color(2));
        tint = c * (max(max(want.r, want.g), want.b) / bright);
    }
    // Played (left of the needle) in full; upcoming dimmer.
    let inten = select(u.q.z, 1.0, xcol < r.x + r.z * 0.5) * u.r.x;
    return vec4<f32>(tint, lit * inten);
}

// The waveform's timing marks at `px`, `d` px from the rail (negative:
// inside the strip, toward the centre).
const TICK_SHORT: f32 = 0.06; // of the strip's height
const TICK_LONG: f32 = 0.13;
fn ticks(px: vec2<f32>, d: f32) -> f32 {
    let r = u.rect;
    let lw = u.q.x;
    let len_long = TICK_LONG * r.w;
    if (d > lw || d < -len_long || u.t.y <= 0.0) {
        return 0.0;
    }
    let xc = r.x + r.z * 0.5;
    let c = (px.x - xc) / u.p.z;
    // The start of the track this column is in: the left edge's, or a
    // splice since; none in the leader, or past the tail.
    var start = u.t.x;
    if (u.e.y > 0.5 && c >= u.e.x) {
        start = max(start, u.e.x);
    }
    let k = i32(u.r.y);
    for (var j = 0; j < 8; j++) {
        if (j >= k) {
            break;
        }
        let s = select(u.s1[j - 4], u.s0[j], j < 4);
        if (s <= c) {
            start = max(start, s);
        }
    }
    if (start < -1e8 || (u.e.w > 0.5 && c > u.e.z)) {
        return 0.0;
    }
    // Seconds into the track; the nearest tick, and how far (px).
    let secs = (c - start) * u.t.y;
    let m = round(secs / u.t.z);
    let dx = abs(secs - m * u.t.z) / u.t.y * u.p.z;
    let long = abs(m * u.t.z / u.t.w - round(m * u.t.z / u.t.w)) < 1e-3;
    let len = select(TICK_SHORT * r.w, len_long, long);
    if (-d > len) {
        return 0.0;
    }
    return cov(dx, lw * 0.5) * select(0.22, 0.32, long);
}

// The waveform's own ink at `px` (its two columns, box-filtered), as
// premultiplied colour: the tape `off` px on along its travel.
fn wave_ink(px: vec2<f32>, off: f32) -> vec4<f32> {
    let r = u.rect;
    let pitch = u.p.z;
    let xc = r.x + r.z * 0.5;
    let x = px.x + off;
    // The pixel's span in columns, and the two columns it can cover.
    let x0 = (x - 0.5 - xc) / pitch + u.p.y;
    let k = floor(x0);
    let w0 = clamp((k + 1.0 - x0) * pitch, 0.0, 1.0);
    // (Where each column is on the glass, for played or not.)
    let cx = xc + (k + 0.5 - u.p.y) * pitch - off;
    let c0 = wave_at(i32(k), px.y, cx);
    let c1 = wave_at(i32(k) + 1, px.y, cx + pitch);
    return vec4<f32>(c0.rgb * c0.a * w0 + c1.rgb * c1.a * (1.0 - w0), c0.a * w0 + c1.a * (1.0 - w0));
}

fn band_wave(px: vec2<f32>) -> vec4<f32> {
    let r = u.rect;
    let pitch = u.p.z;
    let lw = u.q.x;
    let xc = r.x + r.z * 0.5;
    let yc = r.y + r.w * 0.5;
    let half = r.w * 0.5 - lw;
    let grid = u.q.y > 0.5;

    // Everything on the tape (the waveform, its timing marks, splices,
    // ends, the mark) is drawn as the eye sees it go by: spread along the
    // frame's travel (v.z, columns; centred on now), as the dots are, so
    // fine columns under a scratch don't judder and break up. The rails,
    // the centre line and the playhead are the glass: they stay sharp.
    // About a third of the frame's travel (a 126-degree shutter): the fine
    // columns stay clearer, and the smear still bridges most of the step
    // from one frame to the next.
    let travel = u.v.z * pitch * WAVE_SHUTTER;
    let ns = i32(clamp(ceil(abs(travel) / BLUR_STEP_PX), 1.0, f32(BLUR_MAX)));
    var ink = vec4<f32>(0.0);
    var tk = 0.0;
    var sp = 0.0;
    var en = 0.0;
    var mk = 0.0;
    for (var s = 0; s < ns; s++) {
        let tau = select((f32(s) + 0.5) / f32(ns) - 0.5, 0.0, ns == 1);
        let off = travel * tau;
        let p = vec2<f32>(px.x + off, px.y);
        ink += wave_ink(px, off);
        if (grid) {
            tk += ticks(p, abs(px.y - yc) - half);
        }
        sp += splices(p);
        en += ends(p);
        mk += mark(p);
    }
    let w = 1.0 / f32(ns);
    ink *= w;
    tk *= w;
    sp *= w;
    en *= w;
    mk *= w;

    var col = theme.bg.rgb;
    var drawn = false;
    if (grid) {
        // The centre line; the rails at full scale, top and bottom; and the
        // timing marks hanging off them, fixed to the tape (they scroll
        // with it), counted from each track's start as the card's clock
        // is, a short tick every u.t.z s and a long one every u.t.w s.
        col = stroke(col, cov(px.y - yc, lw * 0.35) * 0.10, theme.grid.rgb);
        let rail = cov(abs(px.y - yc) - half, lw * 0.5);
        col = stroke(col, rail * 0.20, theme.grid.rgb);
        col = stroke(col, tk, theme.grid.rgb);
        drawn = true;
    }
    // A file held over the window, a drop's latch: the centre line answers,
    // as the lanes' baselines do.
    let held = max(0.7 * u.w.z, LATCH_LIT * u.w.w);
    if (held > 0.0) {
        let lit = mix(theme.grid.rgb, theme.trace.rgb, u.w.w);
        col = stroke(col, cov(px.y - yc, lw * 0.5) * held, lit);
        drawn = true;
    }
    if (ink.a > 0.0) {
        col = stroke(col, ink.a, ink.rgb / ink.a);
        drawn = true;
    }
    // A file held over the window, a drop's latch (a splice in a wind):
    // the panel, between the rails.
    let warm = max(HOVER_PANEL * u.w.z, LATCH_PANEL * u.w.w);
    if (warm > 0.0 && abs(px.y - yc) <= half) {
        col = stroke(col, warm, theme.trace.rgb);
        drawn = true;
    }
    if (sp > 0.0) {
        col = stroke(col, sp, theme.grid.rgb);
        drawn = true;
    }
    if (en > 0.0) {
        col = stroke(col, en, theme.grid.rgb);
        drawn = true;
    }
    if (mk > 0.0) {
        col = stroke(col, mk, theme.grid.rgb);
        drawn = true;
    }
    let ph = cov(px.x - xc, lw * 0.5) * 0.45;
    if (ph > 0.0) {
        col = stroke(col, ph, theme.grid.rgb);
        drawn = true;
    }
    if (!drawn) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(col, 1.0);
}

// Metronome (q.w = 2): a small dot-matrix panel in the bottom margin, like a
// pinball score display. A ball travels the middle row wall to wall in one
// measured beat (cols: x = trail, from main.rs); the wall columns are dim
// bumpers that flash when the ball meets them (y). With no tempo reading the
// ball rests, dim, in the middle (z). p: (columns, -, dot pitch, rows).
fn metronome(px: vec2<f32>) -> vec4<f32> {
    let r = u.rect;
    let pitch = u.p.z;
    let n = i32(u.p.x);
    let rows = i32(u.p.w);
    let ci = i32(floor((px.x - r.x) / pitch));
    let ri = i32(floor((px.y - r.y) / pitch));
    if (ci < 0 || ci >= n || ri < 0 || ri >= rows) {
        return vec4<f32>(0.0);
    }
    let center = r.xy + (vec2<f32>(f32(ci), f32(ri)) + 0.5) * pitch;
    let c = clamp(pitch * 0.34 + 0.5 - length(px - center), 0.0, 1.0);
    if (c <= 0.0) {
        return vec4<f32>(0.0);
    }
    var col = theme.bg.rgb;
    if (u.q.y > 0.5) {
        col = stroke(col, c * u.v.w, theme.grid.rgb);
    }
    let v = cols[ci];
    var lit = 0.0;
    var tint = theme.trace.rgb;
    if (ri == rows / 2) {
        lit = max(v.x, v.z * 0.4);
    }
    // (q.z: powered, a tape in: the walls stand faintly lit.)
    if ((ci == 0 || ci == n - 1) && u.q.z > 0.5) {
        lit = max(lit, 0.14 + 0.86 * v.y);
        tint = mix(theme.trace.rgb, theme.hot.rgb, v.y);
    }
    if (ri == rows / 2) {
        lit = max(lit, strip_walk(ci, n));
    }
    if (lit > 0.0) {
        col = stroke(col, c * lit, tint);
    }
    return vec4<f32>(col, 1.0);
}

// Strobe (q.w = 3): the edge of the platter under a turntable's strobe
// lamp, below the overview's left end. The platter carries a pair of dots,
// one bright and one dim, per 1/120 s of tape at 1x; the lamp flashes 120
// times a second, so at exactly 1x each flash finds the pairs where the last
// one did, and they stand still. Faster or slower, they drift, in
// proportion. cols[j].x: where the pairs stood at each flash this frame (in
// pairs, 0-1), drawn over each other as the eye sees them; p: (dots,
// flashes, pitch, lamp on). With the lamp off (no tape) the dots are there,
// unlit.
fn strobe(px: vec2<f32>) -> vec4<f32> {
    let r = u.rect;
    let pitch = u.p.z;
    let n = u.p.x;
    let k = i32(u.p.y);
    let cy = r.y + r.w * 0.5;
    var c = 0.0;
    var lit = 0.0;
    for (var j = 0; j < 4; j++) {
        if (j >= k) {
            break;
        }
        let off = 2.0 * cols[j].x; // in dots
        let x = (px.x - r.x) / pitch - off;
        let ci = floor(x);
        let center = vec2<f32>(r.x + (ci + 0.5 + off) * pitch, cy);
        let cj = clamp(pitch * 0.34 + 0.5 - length(px - center), 0.0, 1.0);
        // Dots coming into and leaving the lit arc fade over a dot.
        let edge = clamp(min(ci + 0.5 + off, n - ci - 0.5 - off), 0.0, 1.0);
        // Every other dot (on the platter, so it moves with it) is dim.
        let dim = select(1.0, 0.5, i32(ci) % 2 != 0);
        c = max(c, cj * edge);
        lit += cj * edge * dim / f32(k);
    }
    if (c <= 0.0) {
        return vec4<f32>(0.0);
    }
    var col = theme.bg.rgb;
    col = stroke(col, c * u.v.w, theme.grid.rgb);
    if (u.p.w > 0.5) {
        col = stroke(col, min(lit, 1.0) * 0.75, theme.trace.rgb);
    }
    // The power-on test, on the dots as they stand (the platter at rest).
    let off = select(0.0, 2.0 * cols[0].x, k > 0);
    let wi = floor((px.x - r.x) / pitch - off);
    let wt = strip_walk(i32(wi), i32(n));
    if (wt > 0.0) {
        let center = vec2<f32>(r.x + (wi + 0.5 + off) * pitch, cy);
        let cw = clamp(pitch * 0.34 + 0.5 - length(px - center), 0.0, 1.0);
        col = stroke(col, cw * wt, theme.trace.rgb);
    }
    return vec4<f32>(col, 1.0);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return out(vec4<f32>(0.0));
    }
    if (u.q.w > 0.5 && u.q.w < 1.5) {
        return out(band_lanes(px));
    }
    if (u.q.w > 3.5) {
        return out(band_wave(px));
    }
    // The dot displays (overview, metronome, strobe) are lamps, not ink:
    // left smooth by the 1-bit theme, where a dither of moving dots shimmers.
    smooth_cov = 1.0;
    if (u.q.w > 2.5) {
        return out(strobe(px));
    }
    if (u.q.w > 1.5) {
        return out(metronome(px));
    }
    // The tape moves on through the frame it's shown for, and the eye takes
    // in its travel (v.z, columns): so it's drawn as seen, everything on
    // it spread along the way it went (centred on now). At play that's a
    // pixel or so; winding or thrown, the lamps draw out into streaks, as
    // tape flying past does, where sharp dots stepping a column or so a
    // frame would strobe (the grid crawling, or flickering between the
    // two ways it could have gone).
    let travel = u.v.z * u.p.z;
    let ns = i32(clamp(ceil(abs(travel) / BLUR_STEP_PX), 1.0, f32(BLUR_MAX)));
    var acc = vec3<f32>(0.0);
    var drawn = false;
    for (var k = 0; k < ns; k++) {
        let tau = select((f32(k) + 0.5) / f32(ns) - 0.5, 0.0, ns == 1);
        let t = tape(px, travel * tau);
        acc += t.rgb;
        drawn = drawn || t.a > 0.0;
    }
    var col = acc / f32(ns);
    let xc = r.x + r.z * 0.5;
    // Playhead (none on an empty deck: there's no tape to be at).
    let ph = cov(px.x - xc, u.q.x * 0.5) * 0.45 * select(1.0, 0.0, u.w.y > 0.0);
    if (ph > 0.0) {
        col = stroke(col, ph, theme.grid.rgb);
        drawn = true;
    }
    if (!drawn) {
        return out(vec4<f32>(0.0));
    }
    return out(vec4<f32>(col, 1.0));
}

// Where the dots' columns start in `cols`: this many before the ones in
// view (and as many after), for the travel to read (render.rs, OV_MARGIN).
const OV_MARGIN: i32 = 16;
// The travel is taken in steps of at most this (px), up to this many.
const BLUR_STEP_PX: f32 = 1.5;
const BLUR_MAX: i32 = 64;

// Everything on the tape at `px0`, the tape `off` px on along its travel
// (the lamps, the splices, its ends, the mark): the colour, and whether
// anything's there (a).
fn tape(px0: vec2<f32>, off: f32) -> vec4<f32> {
    let r = u.rect;
    let px = vec2<f32>(px0.x + off, px0.y);
    let pitch = u.p.z;
    let n = i32(u.p.x);
    let half = i32(u.p.w) / 2;
    let xc = r.x + r.z * 0.5;
    let yc = r.y + r.w * 0.5;

    // Which dot this pixel belongs to.
    let rel = floor((px.x - xc) / pitch + u.p.y);
    let dot_x = xc + (rel + 0.5 - u.p.y) * pitch;
    let j = i32(round((px.y - yc) / pitch));
    let dot_y = yc + f32(j) * pitch;
    let d = length(px - vec2<f32>(dot_x, dot_y));
    let c = select(0.0, clamp(pitch * 0.34 + 0.5 - d, 0.0, 1.0), abs(j) <= half);

    var col = theme.bg.rgb;
    var drawn = false;
    if (c > 0.0) {
        if (u.q.y > 0.5) {
            // Unlit dots stay faintly visible, as on a real dot display.
            col = stroke(col, c * u.v.w, theme.grid.rgb);
            drawn = true;
        }
        if (u.w.z > 0.0) {
            col = stroke(col, c * HOVER_WARM * u.w.z, theme.trace.rgb);
            drawn = true;
        }
        if (u.w.y > 0.0) {
            // (The whole columns that fit, centered: the ones drawn.)
            let m = i32(floor(r.z * 0.5 / pitch));
            let ci = i32(rel) + m;
            if (ci >= 0 && ci < 2 * m && abs(j) <= half) {
                let lit = walk(ci, j + half, 2 * m, 2 * half + 1);
                if (lit > 0.0) {
                    col = stroke(col, c * lit, theme.trace.rgb);
                    drawn = true;
                }
            }
        }
        let i = i32(rel) + n / 2 + 1 + OV_MARGIN;
        if (i >= 0 && i < n + 3 + 2 * OV_MARGIN) {
            let v = cols[i];
            if (v.w > 0.5) {
                let steps = f32(half + 1);
                let aj = f32(abs(j));
                let body = clamp(v.x * steps - aj, 0.0, 1.0);
                let extent = clamp(v.y * steps - aj, 0.0, 1.0);
                let lit = max(body, extent * 0.38);
                if (lit > 0.0) {
                    // (Where the dot is, on the glass: past the needle?)
                    let played = dot_x - off < xc;
                    var tint = theme.trace.rgb;
                    if (stereo_hue()) {
                        tint = pan_color(v.z);
                    }
                    col = stroke(col, c * lit * select(u.q.z, 1.0, played) * u.r.x, tint);
                    drawn = true;
                }
            }
        }
    }

    if (c > 0.0 && u.w.w > 0.0) {
        col = stroke(col, c * LATCH_LAMPS * u.w.w, theme.trace.rgb);
        drawn = true;
    }
    let sp = splices(px);
    if (sp > 0.0) {
        col = stroke(col, sp, theme.grid.rgb);
        drawn = true;
    }
    let en = ends(px);
    if (en > 0.0) {
        col = stroke(col, en, theme.grid.rgb);
        drawn = true;
    }
    let mk = mark(px);
    if (mk > 0.0) {
        col = stroke(col, mk, theme.grid.rgb);
        drawn = true;
    }
    return vec4<f32>(col, select(0.0, 1.0, drawn));
}

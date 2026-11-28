//! Meter strip layout. The geometry here feeds both the shader (bar and
//! tick positions) and the text layer (scale labels, readouts), so ticks and
//! their labels always line up.

use crate::text::{Align, TextCanvas, TextImage};

/// Scale: 0 to -24 dB gets the top 70% (3 dB per minor tick), -24 to -60 dB
/// the rest. One scale serves dBTP/dBFS and LUFS alike.
pub const TOP_DB: f32 = 0.0;
pub const KNEE_DB: f32 = -24.0;
pub const KNEE_FRAC: f32 = 0.70;
pub const BOTTOM_DB: f32 = -60.0;
const LABELS: [f32; 8] = [0.0, -6.0, -12.0, -18.0, -24.0, -36.0, -48.0, -60.0];

pub struct Geom {
    pub rect: [f32; 4],
    /// L, R, M, S bar columns (canvas px).
    pub bars: [[f32; 4]; 4],
    pub y_top: f32,
    pub y_bot: f32,
    pub lamp_h: f32,
    pub lamp_gap: f32,
    /// Canvas px per 4K px, for sizes that should scale with the canvas.
    pub unit: f32,
}

pub fn geometry(r: [f32; 4], canvas_h: f32) -> Geom {
    let unit = canvas_h / 2160.0;
    let y_top = r[1] + 96.0 * unit;
    let y_bot = r[1] + r[3] * 0.64;
    let bw = r[2] * 0.11;
    let col = |f: f32| [r[0] + f * r[2], y_top, bw, y_bot - y_top];
    Geom {
        rect: r,
        bars: [col(0.22), col(0.345), col(0.72), col(0.845)],
        y_top,
        y_bot,
        lamp_h: 14.0 * unit,
        lamp_gap: 14.0 * unit,
        unit,
    }
}

pub fn y_of(g: &Geom, db: f32) -> f32 {
    let d = db.clamp(BOTTOM_DB, TOP_DB);
    let f = if d >= KNEE_DB {
        (TOP_DB - d) / (TOP_DB - KNEE_DB) * KNEE_FRAC
    } else {
        KNEE_FRAC + (KNEE_DB - d) / (KNEE_DB - BOTTOM_DB) * (1.0 - KNEE_FRAC)
    };
    g.y_top + f * (g.y_bot - g.y_top)
}

/// Format with a true minus sign, e.g. "−8.4".
pub fn num(x: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, x.abs());
    if x < 0.0 && s.chars().any(|c| c.is_ascii_digit() && c != '0') { format!("\u{2212}{s}") } else { s }
}

/// Text layer for the strip: labels in G (dim), values in R (bright).
pub fn rasterize(g: &Geom, readouts: &[(String, String)]) -> TextImage {
    let r = g.rect;
    let (w, h) = (r[2].ceil().max(1.0) as u32, r[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let (ox, oy) = (r[0], r[1]);
    let u = g.unit;
    let label_px = 26.0 * u;
    let value_px = 36.0 * u;
    let (lbl, val) = (1, 0);

    // Channel letters above the over lamps.
    let head_y = g.y_top - g.lamp_gap - g.lamp_h - 26.0 * u - oy;
    for (b, name) in g.bars.iter().zip(["L", "R", "M", "S"]) {
        t.draw(name, b[0] + b[2] * 0.5 - ox, head_y, label_px, Align::Center, lbl);
    }
    // Scale labels to the left of each group.
    for &db in &LABELS {
        let y = y_of(g, db) - oy;
        let text = num(db as f64, 0);
        t.draw(&text, g.bars[0][0] - 12.0 * u - ox, y, label_px, Align::Right, lbl);
        t.draw(&text, g.bars[2][0] - 12.0 * u - ox, y, label_px, Align::Right, lbl);
    }
    // Units under each group.
    let cap_y = g.y_bot + 40.0 * u - oy;
    let mid = |a: usize, b: usize| (g.bars[a][0] + g.bars[b][0] + g.bars[b][2]) * 0.5 - ox;
    t.draw("dBTP / RMS", mid(0, 1), cap_y, label_px * 0.85, Align::Center, lbl);
    t.draw("LUFS", mid(2, 3), cap_y, label_px * 0.85, Align::Center, lbl);

    // Readouts: label left, value right-aligned.
    let x_label = r[2] * 0.08;
    let x_value = r[2] * 0.92;
    let mut y = g.y_bot + 120.0 * u - oy;
    for (label, value) in readouts {
        if !label.is_empty() {
            t.draw(label, x_label, y, label_px, Align::Left, lbl);
            t.draw(value, x_value, y, value_px, Align::Right, val);
        }
        y += 62.0 * u;
    }
    t.image
}

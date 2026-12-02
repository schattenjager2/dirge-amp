//! Axis labels for the right panel: a few small numbers beside the major
//! grid lines, rasterized once per layout. The image's R channel is the text;
//! G is the text dilated by a couple of pixels, used as a faint halo in the
//! panel's own color so labels stay legible over a bright spectrogram.

use crate::text::{Align, TextCanvas, TextImage};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    /// Frequency along the bottom (x), level on the left (y).
    Spectrum,
    /// Frequency on the left (y).
    Spectrogram,
    /// Band names under the columns, dB scale on the left.
    Bars(crate::rta::Resolution),
}

const FREQS: [(f32, &str); 8] = [
    (50.0, "50 Hz"),
    (100.0, "100"),
    (200.0, "200"),
    (500.0, "500"),
    (1000.0, "1k"),
    (2000.0, "2k"),
    (5000.0, "5k"),
    (10000.0, "10k"),
];

/// `rect` is the panel in canvas px; `unit` is canvas px per 4K px.
pub fn build(axis: Axis, rect: [f32; 4], unit: f32, f_range: (f32, f32), db_range: (f32, f32)) -> TextImage {
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let px = 22.0 * unit;
    let pad = 10.0 * unit;
    let span = (f_range.1 / f_range.0).ln();
    let frac = |f: f32| (f / f_range.0).ln() / span;
    match axis {
        Axis::Spectrum => {
            let y = rect[3] - pad - px * 0.5;
            for (f, name) in FREQS {
                t.draw(name, frac(f) * rect[2] + 6.0 * unit, y, px, Align::Left, 0);
            }
            for db in [-30.0f32, -60.0] {
                let y = (db_range.0 - db) / (db_range.0 - db_range.1) * rect[3];
                let text = format!("{} dB", crate::strip::num(db as f64, 0));
                t.draw(&text, pad, y - px * 0.75, px, Align::Left, 0);
            }
        }
        Axis::Bars(res) => {
            let f = crate::rta::field([0.0, 0.0, rect[2], rect[3]], unit);
            let bands = crate::rta::bands(res);
            let colw = f[2] / bands.len() as f32;
            let y = f[1] + f[3] + 38.0 * unit;
            let mut first = true;
            for (i, (_, name, octave)) in bands.iter().enumerate() {
                // Third octaves: name only the octave centers, as RTAs do.
                if *octave {
                    let text = if first { format!("{name} Hz") } else { name.to_string() };
                    let x = f[0] + (i as f32 + 0.5) * colw;
                    let x = if first { x - t.width_of(" Hz", px) * 0.5 } else { x };
                    t.draw(&text, x, y, px, Align::Center, 0);
                    first = false;
                }
            }
            let (top, bot) = (crate::rta::DB_TOP, crate::rta::DB_BOTTOM);
            for db in [0.0f32, -12.0, -24.0, -36.0, -48.0, -60.0] {
                let y = f[1] + (top - db) / (top - bot) * f[3];
                let text = crate::strip::num(db as f64, 0);
                let text = if db == 0.0 { format!("{text} dB") } else { text };
                t.draw(&text, f[0] - 22.0 * unit, y, px, Align::Right, 0);
            }
        }
        Axis::Spectrogram => {
            for (f, name) in FREQS {
                let y = (1.0 - frac(f)) * rect[3];
                t.draw(name, pad, y - px * 0.75, px, Align::Left, 0);
            }
        }
    }
    let mut img = t.image;
    halo(&mut img, (3.0 * unit).round().max(1.0) as usize);
    img
}

/// G = R dilated by `r` pixels (separable max filter).
fn halo(img: &mut TextImage, r: usize) {
    let (w, h) = (img.width as usize, img.height as usize);
    let src: Vec<u8> = img.pixels.chunks_exact(2).map(|p| p[0]).collect();
    let mut tmp = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
            tmp[y * w + x] = src[y * w + a..=y * w + b].iter().copied().max().unwrap_or(0);
        }
    }
    for x in 0..w {
        for y in 0..h {
            let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
            let m = (a..=b).map(|yy| tmp[yy * w + x]).max().unwrap_or(0);
            img.pixels[(y * w + x) * 2 + 1] = m;
        }
    }
}

/// Labels for the sample histogram in the left panel `rect`: sample value
/// (or dBFS) at left, density decades below, channel names and the window
/// caption above.
pub fn build_hist(scale: crate::hist::Scale, caption: &str, rect: [f32; 4], unit: f32) -> TextImage {
    use crate::hist::{self, Scale, DECADE_HI, DECADE_LO, ROWS};
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let px = 22.0 * unit;
    let f = hist::field([0.0, 0.0, rect[2], rect[3]], unit);
    let y_of = |row: f32| f[1] + row / ROWS as f32 * f[3];
    let x_val = f[0] - 20.0 * unit;
    let num = |x: f64, d: usize| crate::strip::num(x, d);
    match scale {
        Scale::Linear => {
            for v in [1.0f32, 0.5, 0.0, -0.5, -1.0] {
                let s = if v > 0.0 { format!("+{}", num(v as f64, 1)) } else { num(v as f64, 1) };
                let s = if v == 0.0 { "0".to_string() } else { s };
                t.draw(&s, x_val, y_of(hist::label_row_linear(v)), px, Align::Right, 0);
            }
        }
        Scale::Log => {
            for db in [0.0f64, -24.0, -48.0, -72.0, -96.0] {
                let s = if db == 0.0 { "0 dB".to_string() } else { num(db, 0) };
                t.draw(&s, x_val, y_of(hist::label_row_db(db, true)), px, Align::Right, 0);
                t.draw(&s, x_val, y_of(hist::label_row_db(db, false)), px, Align::Right, 0);
            }
            t.draw("\u{2212}\u{221e}", x_val, y_of(ROWS as f32 * 0.5), px, Align::Right, 0);
        }
    }
    // Density decades on the right half (the left half mirrors it).
    let cx = f[0] + f[2] * 0.5;
    let half = f[2] * 0.5;
    let y = f[1] + f[3] + 38.0 * unit;
    let sup = |n: i32| -> String {
        let digits = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];
        format!("10\u{207b}{}", digits[n.unsigned_abs() as usize])
    };
    let mut d = DECADE_LO + 1.0;
    while d <= DECADE_HI + 0.01 {
        let x = cx + (d - DECADE_LO) / (DECADE_HI - DECADE_LO) * half;
        t.draw(&sup(d as i32), x, y, px * 0.9, Align::Center, 0);
        d += 2.0;
    }
    let ty = f[1] - 30.0 * unit;
    t.draw("L", f[0] + 4.0 * unit, ty, px, Align::Left, 0);
    t.draw("R", f[0] + f[2] - 4.0 * unit, ty, px, Align::Right, 0);
    t.draw(caption, cx, ty, px * 0.9, Align::Center, 0);
    t.image
}

/// Axis labels for the cycle return map in the left panel `rect`, in the G
/// channel (drawn in the grid color by card.wgsl).
pub fn build_return_map(rect: [f32; 4], unit: f32) -> TextImage {
    use crate::render::{RMAP_F, RMAP_HI, RMAP_LO};
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let px = 22.0 * unit;
    let (fw, fh) = (rect[2], rect[3]);
    let frac = |f: f32| (f / RMAP_F.0).ln() / (RMAP_F.1 / RMAP_F.0).ln();
    let x_of = |f: f32| fw * (RMAP_LO + frac(f) * (RMAP_HI - RMAP_LO));
    let y_of = |f: f32| fh * (1.0 - RMAP_LO - frac(f) * (RMAP_HI - RMAP_LO));
    let base = fh * (1.0 - RMAP_LO);
    for (f, name) in FREQS {
        t.draw(name, x_of(f), base + 34.0 * unit, px, Align::Center, 1);
        t.draw(name, fw * RMAP_LO - 16.0 * unit, y_of(f), px, Align::Right, 1);
    }
    t.draw("this cycle \u{2192}", fw * RMAP_HI, base + 74.0 * unit, px * 0.9, Align::Right, 1);
    t.draw("\u{2191} next cycle", fw * RMAP_LO + 14.0 * unit, fh * (1.0 - RMAP_HI) + 24.0 * unit, px * 0.9, Align::Left, 1);
    t.image
}

/// Band overview lane captions, right-aligned in the left margin `rect`
/// (lanes top to bottom: HIGH, MID, LOW; `gap` px between lanes).
/// How far the scope's text layer reaches left of the panel (4K px): room
/// for the trigger marks just outside the frame.
pub const SCOPE_LEFT: f32 = 40.0;

/// The waveform scope's readout, like a scope's on-screen readout: each
/// lane's name in its top-left headroom, the settings line in the bottom
/// headroom (right-aligned), and a ▸ just outside the frame at the zero line
/// of each lane the trigger watches (it locks at the left edge, rising
/// through zero). `rect` is the panel; the image starts SCOPE_LEFT to its
/// left. G channel (caption color) throughout.
pub fn build_scope(rect: [f32; 4], unit: f32, headroom: f32, lanes: &[String], readout: &str, trig: &[usize]) -> TextImage {
    let left = SCOPE_LEFT * unit;
    let (w, h) = ((rect[2] + left).ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let n = lanes.len().max(1) as f32;
    let lane_h = rect[3] / n;
    let head = lane_h * 0.5 * (1.0 - headroom);
    let pad = 12.0 * unit;
    for (k, name) in lanes.iter().enumerate() {
        t.draw(name, left + pad, k as f32 * lane_h + head * 0.5, 17.0 * unit, Align::Left, 1);
    }
    t.draw(readout, left + rect[2] - pad, rect[3] - head * 0.5, 19.0 * unit, Align::Right, 1);
    for &k in trig {
        t.draw("▸", left - 4.0 * unit, (k as f32 + 0.5) * lane_h, 22.0 * unit, Align::Right, 1);
    }
    t.image
}

/// The strobe's pitch readout ("+0.5%") in the captions' ink, at `px` or
/// smaller to fit `rect`, right-aligned to its edge in the left margin, in
/// line with the band captions; a first line (before a newline: the
/// platter's speed, "½") sits over it, as a caption over its value.
pub fn build_strobe_label(text: &str, rect: [f32; 4], unit: f32, px: f32) -> TextImage {
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let room = rect[2] - 22.0 * unit;
    let lines: Vec<&str> = text.split('\n').collect();
    let width = lines.iter().map(|l| t.width_of(l, px)).fold(0.0, f32::max);
    let px = if width > room && width > 0.0 { px * room / width } else { px };
    let x = rect[2] - 18.0 * unit;
    let y = rect[3] * 0.5;
    for (k, line) in lines.iter().rev().enumerate() {
        t.draw(line, x, y - k as f32 * 1.25 * px, px, Align::Right, 1);
    }
    t.image
}

/// `short`: H / M / L, drawn at `px` (compact mode, where the margin is
/// narrow and the window small); otherwise HIGH / MID / LOW.
pub fn build_band_lanes(rect: [f32; 4], gap: f32, unit: f32, short: Option<f32>) -> TextImage {
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let lane = (rect[3] - 2.0 * gap) / 3.0;
    let (names, px) = match short {
        Some(px) => (["H", "M", "L"], px),
        None => (["HIGH", "MID", "LOW"], 17.0 * unit),
    };
    for (k, name) in names.into_iter().enumerate() {
        let y = k as f32 * (lane + gap) + lane * 0.5;
        t.draw(name, rect[2] - 18.0 * unit, y, px, Align::Right, 1);
    }
    t.image
}

/// The album art pane's caption, in the captions' ink: what the picture is,
/// centered in `rect` (a strip below it), or a quiet "no art" in the middle
/// of the pane. With the album's title (its tag), that goes above in the
/// values' ink, as a sleeve's title over the small print, with its year
/// after a dot (the title shortened to fit, never the year).
/// `px`: the text's size (canvas px).
pub fn build_art_caption(album: Option<&str>, year: Option<u32>, text: &str, rect: [f32; 4], px: f32) -> TextImage {
    let (w, h) = (rect[2].ceil().max(1.0) as u32, rect[3].ceil().max(1.0) as u32);
    let mut t = TextCanvas::new(w, h);
    let mid = rect[3] * 0.5;
    match album {
        Some(album) => {
            let tail = year.map_or(String::new(), |y| format!(" \u{00b7} {y}"));
            let room = rect[2] * 0.92 - t.width_of(&tail, px);
            let mut s = album.to_string();
            while t.width_of(&s, px) > room && s.chars().count() > 1 {
                let n = s.chars().count();
                s = s.chars().take(n.saturating_sub(2)).chain(['\u{2026}']).collect();
            }
            s.push_str(&tail);
            t.draw(&s, rect[2] * 0.5, mid - 0.8 * px, px, Align::Center, 0);
            t.draw(text, rect[2] * 0.5, mid + 0.8 * px, px, Align::Center, 1);
        }
        None => t.draw(text, rect[2] * 0.5, mid, px, Align::Center, 1),
    }
    t.image
}

#[cfg(test)]
mod strobe_label_tests {
    use super::*;

    /// The readout fits the margin: nothing drawn left of its edge.
    #[test]
    fn strobe_label_fits() {
        for (text, w, px) in [("\u{25c0} \u{2212}0.5%", 130.0f32, 30.0f32), ("+8.0%", 108.0, 60.0), ("0.0%", 130.0, 17.0), ("45\u{2192}33\n\u{25c0} \u{2212}8.0%", 130.0, 17.0), ("\u{00bd}\n+0.5%", 130.0, 17.0)] {
            let img = build_strobe_label(text, [0.0, 0.0, w, 70.0], 1.0, px);
            let mut left = img.width;
            for y in 0..img.height {
                for x in 0..img.width {
                    let i = ((y * img.width + x) * 2) as usize;
                    if img.pixels[i] > 0 || img.pixels[i + 1] > 0 {
                        left = left.min(x);
                    }
                }
            }
            println!("{text:?} in {w} px at {px}: leftmost ink at x = {left}");
            assert!(left >= 2, "{text:?} clipped (leftmost ink at {left})");
        }
    }
}

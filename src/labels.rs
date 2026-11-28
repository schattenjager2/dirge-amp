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

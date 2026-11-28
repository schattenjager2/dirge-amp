//! Minimal CPU text rasterizer for the help overlay.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};

static FONT: &[u8] = include_bytes!("../assets/DejaVuSansMono.ttf");

/// An RG8 coverage image: R = key column, G = description column.
pub struct TextImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Lay out `(key, description)` rows in two aligned columns at `px` pixels.
/// The image includes padding so the overlay panel can be drawn behind it.
pub fn rasterize(rows: &[(String, String)], px: f32) -> TextImage {
    let font = FontRef::try_from_slice(FONT).expect("bundled font");
    let scale = PxScale::from(px);
    let sf = font.as_scaled(scale);
    let advance = sf.h_advance(font.glyph_id('0'));
    let line_h = (sf.height() + sf.line_gap()) * 1.25;
    let pad = (px * 0.9).round();

    let key_chars = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    let desc_chars = rows.iter().map(|(_, d)| d.chars().count()).max().unwrap_or(0);
    let desc_x = pad + (key_chars as f32 + 2.0) * advance;
    let width = (desc_x + desc_chars as f32 * advance + pad).ceil() as u32;
    let height = (pad * 2.0 + line_h * rows.len() as f32 - (line_h - sf.height())).ceil() as u32;
    let mut pixels = vec![0u8; (width * height * 2) as usize];

    let mut draw = |text: &str, x0: f32, baseline: f32, channel: usize| {
        let mut x = x0;
        for c in text.chars() {
            let glyph = font.glyph_id(c).with_scale_and_position(scale, point(x, baseline));
            x += advance;
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let b = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px >= 0 && py >= 0 && (px as u32) < width && (py as u32) < height {
                    let i = ((py as u32 * width + px as u32) * 2) as usize + channel;
                    pixels[i] = pixels[i].max((cov.clamp(0.0, 1.0) * 255.0) as u8);
                }
            });
        }
    };
    for (i, (key, desc)) in rows.iter().enumerate() {
        let baseline = pad + sf.ascent() + i as f32 * line_h;
        draw(key, pad, baseline, 0);
        draw(desc, desc_x, baseline, 1);
    }
    TextImage { width, height, pixels }
}

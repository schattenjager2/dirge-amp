//! Album art: the picture that comes with a track, shown as it is.
//!
//! Where from, in order: the front cover embedded in the file's tags (ID3
//! APIC, FLAC PICTURE), else the first embedded picture; else an image in
//! the track's folder, picked by name in a fixed order (cover, folder,
//! front, album, albumart*), so the same folder always shows the same one;
//! failing that, the folder's only picture, if it has just one (scene
//! releases name theirs "00-<release>.jpg"). Nothing is guessed among
//! several: no art is "no art".
//!
//! Shown honestly: its aspect never changes, nothing is cropped or tinted.
//! Larger than the panel, it's scaled down (Lanczos, in linear light, so
//! fine contrast doesn't darken); smaller, it's enlarged by whole multiples
//! of the screen's pixels with no smoothing, so a small picture looks small
//! and crisp rather than blurred into pretending otherwise. The caption says
//! what it is: "1400 × 1400 · JPEG · embedded".

use std::io::Cursor;
use std::path::Path;

use image::{ImageDecoder, ImageFormat, ImageReader};

pub struct Art {
    /// The picture's size in the file.
    pub width: u32,
    pub height: u32,
    /// Linear-light RGBA, f32 per channel (for scaling), straight alpha,
    /// at most MAX_SIDE on its long side (`lw` x `lh`).
    linear: Vec<f32>,
    lw: u32,
    lh: u32,
    pub caption: String,
    /// The picture as stored: its size (bytes), format and where it was
    /// found ("embedded", or the file's name).
    pub file_bytes: usize,
    pub format: &'static str,
    pub source: String,
}

impl Art {
    /// The memory the decoded picture holds here (bytes).
    pub fn heap_bytes(&self) -> u64 {
        (self.linear.capacity() * 4) as u64
    }
}

/// The pane never shows more than ~1300 canvas px, so a larger picture is
/// kept reduced to this (long side) once it's read: a 3685 px scan would
/// otherwise hold ~200 MB in linear light.
const MAX_SIDE: u32 = 1600;
/// Longest file name shown in the caption before it's shortened.
const MAX_NAME_CHARS: usize = 40;

/// The art for the audio file at `path`, if it has any.
pub fn find(path: &Path) -> Option<Art> {
    let (bytes, source) = embedded(path).map(|b| (b, "embedded".to_string())).or_else(|| folder(path))?;
    let file_bytes = bytes.len();
    let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok()?;
    let format = match reader.format()? {
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Png => "PNG",
        _ => return None,
    };
    let mut dec = reader.into_decoder().ok()?;
    // Cameras and scanners record which way up the picture goes.
    let orientation = dec.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(dec).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let rgba = img.to_rgba8();
    drop(img);
    let (width, height) = rgba.dimensions();
    // Reduce a large picture on the way into linear light: average whole
    // k x k blocks (exact, in linear light), then Lanczos the rest. (A side
    // that isn't a multiple of k loses its last few pixels, under one
    // pixel on screen.)
    let k = (width.max(height) / MAX_SIDE).max(1);
    let (bw, bh) = (width / k, height / k);
    let mut linear = vec![0f32; (bw * bh * 4) as usize];
    let norm = 1.0 / (k * k) as f32;
    for y in 0..bh {
        for x in 0..bw {
            let mut acc = [0f32; 4];
            for dy in 0..k {
                for dx in 0..k {
                    let p = rgba.get_pixel(x * k + dx, y * k + dy);
                    acc[0] += to_linear(p[0]);
                    acc[1] += to_linear(p[1]);
                    acc[2] += to_linear(p[2]);
                    acc[3] += p[3] as f32 / 255.0;
                }
            }
            let i = ((y * bw + x) * 4) as usize;
            for c in 0..4 {
                linear[i + c] = acc[c] * norm;
            }
        }
    }
    drop(rgba);
    let (mut lw, mut lh) = (bw, bh);
    if lw.max(lh) > MAX_SIDE {
        let s = MAX_SIDE as f32 / lw.max(lh) as f32;
        let (tw, th) = (((lw as f32 * s).round() as u32).max(1), ((lh as f32 * s).round() as u32).max(1));
        let src = image::ImageBuffer::<image::Rgba<f32>, Vec<f32>>::from_raw(lw, lh, linear)?;
        linear = image::imageops::resize(&src, tw, th, image::imageops::FilterType::Lanczos3).into_raw();
        (lw, lh) = (tw, th);
    }
    let source = if source.chars().count() > MAX_NAME_CHARS {
        source.chars().take(MAX_NAME_CHARS - 1).collect::<String>() + "\u{2026}"
    } else {
        source
    };
    let caption = format!("{width} \u{00d7} {height} \u{00b7} {format} \u{00b7} {source}");
    Some(Art { width, height, linear, lw, lh, caption, file_bytes, format, source })
}

fn to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u8
}

/// The front cover from the file's tags, else its first picture.
fn embedded(path: &Path) -> Option<Vec<u8>> {
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::{MetadataOptions, StandardVisualKey, Visual};
    use symphonia::core::probe::Hint;
    let front = |visuals: &[Visual]| {
        let i = visuals.iter().position(|v| v.usage == Some(StandardVisualKey::FrontCover)).unwrap_or(0);
        visuals.get(i).map(|v| v.data.to_vec())
    };
    // An AIFF's pictures are in its ID3 chunk (see audio::aiff_id3).
    if crate::aiff::is_aiff(path) {
        return front(crate::audio::aiff_id3(path)?.visuals());
    }
    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut probed =
        symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
    let mut visuals: Vec<Visual> = Vec::new();
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current().cloned()) {
        visuals.extend(rev.visuals().iter().cloned());
    }
    if let Some(rev) = probed.format.metadata().current() {
        visuals.extend(rev.visuals().iter().cloned());
    }
    front(&visuals)
}

/// Names an album's picture goes by, most telling first.
const NAMES: [&str; 5] = ["cover", "folder", "front", "album", "albumart"];

/// A picture beside the file, by name (see NAMES; "albumart*" covers
/// Windows Media's AlbumArt_{...}_Large.jpg), else the folder's only
/// picture. Returns its bytes and name.
fn folder(path: &Path) -> Option<(Vec<u8>, String)> {
    let dir = path.parent()?;
    let mut best: Option<(usize, String, std::path::PathBuf)> = None;
    let mut images = Vec::new();
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let ext = p.extension().and_then(|x| x.to_str()).map(str::to_lowercase);
        if !matches!(ext.as_deref(), Some("jpg" | "jpeg" | "png")) {
            continue;
        }
        images.push(p.clone());
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_lowercase();
        let rank = NAMES.iter().position(|n| stem == *n || (*n == "albumart" && stem.starts_with(n)));
        let Some(rank) = rank else { continue };
        // Larger "albumart" variants first; then alphabetical, for a stable pick.
        let key = format!("{}{stem}", if stem.ends_with("large") { "0" } else { "1" });
        if best.as_ref().is_none_or(|(r, k, _)| (rank, &key) < (*r, k)) {
            best = Some((rank, key, p));
        }
    }
    let p = match best {
        Some((_, _, p)) => p,
        None if images.len() == 1 => images.pop()?,
        None => return None,
    };
    let name = p.file_name()?.to_string_lossy().into_owned();
    Some((std::fs::read(&p).ok()?, name))
}

/// How to show `w` x `h` art in a space of `aw` x `ah` screen pixels:
/// scaled down to fit (keeping its aspect) when larger, else enlarged by
/// the largest whole multiple that fits. Returns the size on screen and
/// whether it's an enlargement (drawn without smoothing).
pub fn fit(w: u32, h: u32, aw: f32, ah: f32) -> ((u32, u32), bool) {
    let (w, h) = (w as f32, h as f32);
    let s = (aw / w).min(ah / h);
    if s >= 1.0 {
        let k = s.floor();
        (((w * k) as u32, (h * k) as u32), true)
    } else {
        (((w * s).round().max(1.0) as u32, (h * s).round().max(1.0) as u32), false)
    }
}

impl Art {
    /// The picture at `tw` x `th` pixels, sRGB RGBA8: scaled down with a
    /// Lanczos filter in linear light, or enlarged without smoothing (each
    /// pixel a solid block) when `enlarge`.
    pub fn render(&self, tw: u32, th: u32, enlarge: bool) -> Vec<u8> {
        let src = image::ImageBuffer::<image::Rgba<f32>, &[f32]>::from_raw(self.lw, self.lh, &self.linear[..])
            .expect("art buffer");
        let filter = if enlarge { image::imageops::FilterType::Nearest } else { image::imageops::FilterType::Lanczos3 };
        let out = image::imageops::resize(&src, tw.max(1), th.max(1), filter);
        out.into_raw()
            .chunks(4)
            .flat_map(|p| [to_srgb(p[0]), to_srgb(p[1]), to_srgb(p[2]), (p[3].clamp(0.0, 1.0) * 255.0).round() as u8])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_scales_down_or_enlarges_by_whole_multiples() {
        // Larger: down to fit, aspect kept.
        assert_eq!(fit(3000, 3000, 600.0, 500.0), ((500, 500), false));
        assert_eq!(fit(1500, 1200, 600.0, 600.0), ((600, 480), false));
        // Smaller: the largest whole multiple that fits.
        assert_eq!(fit(300, 300, 700.0, 650.0), ((600, 600), true));
        assert_eq!(fit(300, 300, 300.0, 300.0), ((300, 300), true));
    }

    #[test]
    fn srgb_round_trip() {
        for v in [0u8, 1, 17, 128, 254, 255] {
            assert_eq!(to_srgb(to_linear(v)), v);
        }
    }
}

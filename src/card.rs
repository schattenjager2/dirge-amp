//! The file card: a small spec block in the bottom-right margin, like the
//! label on a tape. A title line, a hairline rule, then columns of small
//! letter-spaced captions over their values, right-aligned to the margin.
//! Everything on it is read from the file or the playback clock.
//!
//! Image channels: R = title and values, G = captions. The rule is drawn by
//! the shader, so it stays one hairline at any size. It doubles as the tape's
//! take-up reel: a slightly brighter stretch fills it from the left as the
//! tape plays (see FrameParams::card), with no marks and no numbers.
//!
//! A "[+]" after the title, in the captions' dimmer ink, says there's more
//! on the tape after this track; it's gone on the last one.

use crate::text::{Align, TextCanvas, TextImage};

pub struct CardImage {
    pub image: TextImage,
    /// Rule: (x, y, width) in image px.
    pub rule: [f32; 3],
}

const TITLE_PX: f32 = 30.0;
const CAPTION_PX: f32 = 17.0;
pub const VALUE_PX: f32 = 26.0;
/// Card height (4K px at scale 1).
pub const HEIGHT: f32 = 122.0;
const COLUMN_GAP: f32 = 56.0;
/// Extra space between caption letters (4K px).
const TRACKING: f32 = 3.5;
/// Longest title before it's shortened with an ellipsis.
const MAX_TITLE_CHARS: usize = 64;

/// The mark after the title when the tape goes on past this track.
const MORE: &str = "[+]";

/// Height of each further row of fields when the card is folded (4K px).
pub const ROW_HEIGHT: f32 = 66.0;

/// `fields` are (caption, value) columns, left to right; `more`: the tape
/// goes on after this track; `rows`: 1, or 2 to fold the fields into two
/// rows (compact mode: a narrower card); `unit` is canvas px per 4K px.
pub fn build(title: &str, more: bool, fields: &[(String, String)], rows: usize, unit: f32) -> CardImage {
    let u = unit;
    let rows = rows.max(1);
    let title: String = if title.chars().count() > MAX_TITLE_CHARS {
        title.chars().take(MAX_TITLE_CHARS - 1).collect::<String>() + "…"
    } else {
        title.to_string()
    };
    // Measure with a scratch canvas (same font).
    let m = TextCanvas::new(1, 1);
    let tracked = |s: &str, px: f32| {
        let n = s.chars().count();
        m.width_of(s, px) + TRACKING * u * n.saturating_sub(1) as f32
    };
    // Fields fill rows left to right, the last row taking any extra (so
    // seven fold as the file's three over the playback path's four, and
    // eight, with the mark, over its five); a column is as wide as its
    // widest field in any row.
    let base = (fields.len().saturating_sub(1) / rows).max(1);
    let place = |i: usize| {
        let r = (i / base).min(rows - 1);
        (r, i - r * base)
    };
    let ncols = (0..fields.len()).map(|i| place(i).1 + 1).max().unwrap_or(1);
    let mut cols = vec![0.0f32; ncols];
    for (i, (c, v)) in fields.iter().enumerate() {
        let w = tracked(c, CAPTION_PX * u).max(m.width_of(v, VALUE_PX * u));
        let col = place(i).1;
        cols[col] = cols[col].max(w);
    }
    let cols_w = cols.iter().sum::<f32>() + COLUMN_GAP * u * cols.len().saturating_sub(1) as f32;
    // The mark is added after shortening, so it's never cut off.
    let more_w = if more { m.width_of(&format!(" {MORE}"), TITLE_PX * u) } else { 0.0 };
    let title_w = m.width_of(&title, TITLE_PX * u) + more_w;
    let pad = 4.0 * u;
    let w = cols_w.max(title_w);
    let height = HEIGHT + ROW_HEIGHT * (rows - 1) as f32;
    let (iw, ih) = ((w + 2.0 * pad).ceil() as u32, (height * u).ceil() as u32);
    let right = iw as f32 - pad;

    let mut t = TextCanvas::new(iw, ih);
    let title_y = 18.0 * u;
    let rule_y = (46.0 * u).round() + 0.5;
    let caption_y = 72.0 * u;
    let value_y = 104.0 * u;
    t.draw(&title, right - more_w, title_y, TITLE_PX * u, Align::Right, 0);
    if more {
        t.draw(MORE, right, title_y, TITLE_PX * u, Align::Right, 1);
    }
    let left = right - cols_w;
    for (i, (caption, value)) in fields.iter().enumerate() {
        let (r, c) = place(i);
        let x = left + cols[..c].iter().sum::<f32>() + COLUMN_GAP * u * c as f32;
        let dy = ROW_HEIGHT * u * r as f32;
        let mut cx = x;
        for ch in caption.chars() {
            let s = ch.to_string();
            t.draw(&s, cx, caption_y + dy, CAPTION_PX * u, Align::Left, 1);
            cx += t.width_of(&s, CAPTION_PX * u) + TRACKING * u;
        }
        t.draw(value, x, value_y + dy, VALUE_PX * u, Align::Left, 0);
    }
    CardImage { image: t.image, rule: [right - w, rule_y, w] }
}

/// The mark's place: "2:14.3" in this track, "track 3 · 2:14.3" in
/// another (to the tenth: it's for finding a place again).
pub fn mark(track: Option<usize>, secs: f64) -> String {
    let d = (secs.max(0.0) * 10.0) as u64;
    let (s, tenth) = (d / 10, d % 10);
    let t = if s >= 3600 { format!("{}:{:02}:{:02}.{tenth}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}.{tenth}", s / 60, s % 60) };
    match track {
        Some(n) => format!("track {n} \u{00b7} {t}"),
        None => t,
    }
}

/// "44.1 kHz", "48 kHz".
pub fn rate(sr: u32) -> String {
    if sr.is_multiple_of(1000) { format!("{} kHz", sr / 1000) } else { format!("{:.1} kHz", sr as f64 / 1000.0) }
}

/// The rate the sound hardware is actually running at, whether that is the
/// file's own rate, and whether the file plays at its own speed: "44.1 kHz ·
/// native", "48 kHz · resampled", "44.1 kHz · varispeed +4.0%", "44.1 kHz ·
/// reverse" (bit-exact, backwards), "44.1 kHz · reverse −4.0%", "44.1 kHz ·
/// half speed", "44.1 kHz · reverse · 45 at 33 +1.0%". `speed` is the pitch
/// (1 ± a few %), `reverse` its direction, `platter` the platter's speed
/// under it when that's not normal. With several running streams, the one
/// at the file's rate (if any) is ours.
pub fn output(
    hw: &[crate::audio::HwStream],
    file_rate: u32,
    app_resampled: bool,
    speed: f64,
    reverse: bool,
    platter: Option<&str>,
) -> String {
    let hit = hw.iter().find(|h| h.rate == file_rate).or(hw.first());
    let Some(h) = hit else { return "\u{2014}".into() };
    let mut out = rate(h.rate);
    let native = h.rate == file_rate && !app_resampled;
    let pct = ((speed - 1.0) * 1000.0).round() / 10.0;
    let off = if pct == 0.0 { String::new() } else { format!(" {}{:.1}%", if pct > 0.0 { "+" } else { "\u{2212}" }, pct.abs()) };
    if !native {
        out += " \u{00b7} resampled";
    }
    if reverse {
        out += " \u{00b7} reverse";
    }
    match platter {
        Some(p) => out += &format!(" \u{00b7} {p}{off}"),
        None if reverse => out += &off,
        None if !off.is_empty() => out += &format!(" \u{00b7} varispeed{off}"),
        None if native => out += " \u{00b7} native",
        None => {}
    }
    out
}

/// Elapsed / total, both in the total's format so digits don't shift:
/// "3:07 / 6:42", "0:12:04 / 1:02:13".
pub fn counter(pos_secs: f64, total_secs: f64) -> String {
    let hours = total_secs >= 3600.0;
    let f = |s: f64| {
        let s = s.max(0.0) as u64;
        if hours {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    };
    format!("{} / {}", f(pos_secs.min(total_secs)), f(total_secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FileInfo;

    #[test]
    fn formatting() {
        assert_eq!(rate(44100), "44.1 kHz");
        assert_eq!(rate(96000), "96 kHz");
        assert_eq!(counter(187.9, 402.0), "3:07 / 6:42");
        assert_eq!(counter(724.0, 3733.0), "0:12:04 / 1:02:13");
        assert_eq!(mark(None, 134.37), "2:14.3");
        assert_eq!(mark(Some(3), 3725.0), "track 3 \u{00b7} 1:02:05.0");
        let wav = FileInfo { codec: "pcm_s24le".into(), bits: Some(24), ..Default::default() };
        assert_eq!(wav.encoding(), "24-bit PCM");
        let f32w = FileInfo { codec: "pcm_f32le".into(), bits: Some(32), ..Default::default() };
        assert_eq!(f32w.encoding(), "32-bit float");
        let mp3 = FileInfo { codec: "mp3".into(), kbps: Some((319.6, false)), ..Default::default() };
        assert_eq!(mp3.encoding(), "320 kbps");
        let vbr = FileInfo { codec: "mp3".into(), kbps: Some((245.2, true)), ..Default::default() };
        assert_eq!(vbr.encoding(), "VBR 245 kbps");
        let flac = FileInfo { codec: "flac".into(), bits: Some(16), kbps: Some((900.0, true)), ..Default::default() };
        assert_eq!(flac.encoding(), "16-bit");
    }

    #[test]
    fn output_says_how_it_plays() {
        use crate::audio::HwStream;
        let hw = |r| vec![HwStream { card: "c".into(), rate: r, format: "S24_LE".into() }];
        assert_eq!(output(&hw(44100), 44100, false, 1.0, false, None), "44.1 kHz \u{00b7} native");
        assert_eq!(output(&hw(48000), 44100, true, 1.0, false, None), "48 kHz \u{00b7} resampled");
        assert_eq!(output(&hw(44100), 44100, false, 1.04, false, None), "44.1 kHz \u{00b7} varispeed +4.0%");
        assert_eq!(output(&hw(44100), 44100, false, 0.999, false, None), "44.1 kHz \u{00b7} varispeed \u{2212}0.1%");
        assert_eq!(output(&hw(44100), 44100, false, 1.0, true, None), "44.1 kHz \u{00b7} reverse");
        assert_eq!(output(&hw(44100), 44100, false, 0.96, true, None), "44.1 kHz \u{00b7} reverse \u{2212}4.0%");
        assert_eq!(output(&hw(48000), 44100, true, 1.08, false, None), "48 kHz \u{00b7} resampled \u{00b7} varispeed +8.0%");
        assert_eq!(output(&[], 44100, false, 1.04, false, None), "\u{2014}");
        assert_eq!(output(&hw(44100), 44100, false, 1.0, false, Some("half speed")), "44.1 kHz \u{00b7} half speed");
        assert_eq!(output(&hw(44100), 44100, false, 1.012, false, Some("45 at 33")), "44.1 kHz \u{00b7} 45 at 33 +1.2%");
        assert_eq!(
            output(&hw(44100), 44100, false, 0.99, true, Some("45 at 33")),
            "44.1 kHz \u{00b7} reverse \u{00b7} 45 at 33 \u{2212}1.0%"
        );
        assert_eq!(output(&hw(48000), 44100, true, 1.0, false, Some("half speed")), "48 kHz \u{00b7} resampled \u{00b7} half speed");
    }
}

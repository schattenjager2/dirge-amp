//! An MP3's encoder settings, from the info tag its encoder wrote into the
//! first frame: the Xing / Info header and, after it, LAME's extension
//! (encoder version, VBR method, lowpass filter, preset). It's a fact
//! about the file that explains what the spectrum shows: the shelf where
//! the encoder's lowpass cut everything above it.
//!
//! Only what the tag says is shown. FFmpeg (and some other tools) write
//! the tag with the settings left empty: then it's just who wrote it.

use std::io::Read;
use std::path::Path;

/// What an MP3's info tag says about how it was encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoder {
    /// "LAME 3.100", "FFmpeg", ...
    pub name: String,
    /// "CBR", "ABR 192", "V0", "preset standard", "VBR"; None when the tag
    /// doesn't say.
    pub mode: Option<String>,
    /// The lowpass filter (Hz); None when the tag doesn't say.
    pub lowpass: Option<u32>,
}

impl Encoder {
    /// "LAME 3.100 · V0 · lowpass 22.1 kHz", as much as the tag says.
    pub fn text(&self) -> String {
        let mut parts = vec![self.name.clone()];
        parts.extend(self.mode.clone());
        if let Some(hz) = self.lowpass {
            parts.push(format!("lowpass {:.1} kHz", hz as f64 / 1000.0));
        }
        parts.join(" \u{00b7} ")
    }
}

/// Read `path`'s info tag (None: not an MP3 with one).
pub fn read(path: &Path) -> Option<Encoder> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 10];
    f.read_exact(&mut head).ok()?;
    // Past an ID3v2 tag (it can hold large artwork), then enough for the
    // first frame.
    let id3 = id3_len(&head).unwrap_or(0);
    let mut buf = head.to_vec();
    f.take(id3 as u64 + 64 * 1024).read_to_end(&mut buf).ok()?;
    parse(&buf)
}

/// An ID3v2 tag's whole length (header, body, footer), if `b` starts one.
fn id3_len(b: &[u8]) -> Option<usize> {
    if b.len() < 10 || &b[..3] != b"ID3" {
        return None;
    }
    // Sync-safe: seven bits a byte.
    let size = b[6..10].iter().fold(0usize, |a, &x| (a << 7) | (x & 0x7f) as usize);
    Some(10 + size + if b[5] & 0x10 != 0 { 10 } else { 0 })
}

/// The first MPEG audio frame header at or after `from`.
fn first_frame(b: &[u8], from: usize) -> Option<usize> {
    (from..b.len().saturating_sub(4)).find(|&i| {
        b[i] == 0xFF
            && b[i + 1] & 0xE0 == 0xE0
            && (b[i + 1] >> 3) & 3 != 1 // version: not reserved
            && (b[i + 1] >> 1) & 3 == 1 // layer III
            && !matches!(b[i + 2] >> 4, 0 | 15) // a real bitrate
            && (b[i + 2] >> 2) & 3 != 3 // a real sample rate
    })
}

/// The info tag in a file's leading bytes.
pub fn parse(b: &[u8]) -> Option<Encoder> {
    let i = first_frame(b, id3_len(b).unwrap_or(0))?;
    let mpeg1 = (b[i + 1] >> 3) & 3 == 3;
    let mono = b[i + 3] >> 6 == 3;
    // The tag sits after the frame's side information.
    let side = match (mpeg1, mono) {
        (true, false) => 32,
        (true, true) => 17,
        (false, false) => 17,
        (false, true) => 9,
    };
    let x = i + 4 + side;
    let tag = b.get(x..x + 8)?;
    if &tag[..4] != b"Xing" && &tag[..4] != b"Info" {
        return None;
    }
    let flags = u32::from_be_bytes([tag[4], tag[5], tag[6], tag[7]]);
    // Frames, bytes, table of contents, quality: each there if flagged.
    let p = x + 8 + [(1, 4), (2, 4), (4, 100), (8, 4)].iter().filter(|(bit, _)| flags & bit != 0).map(|(_, n)| n).sum::<usize>();
    let ext = b.get(p..p + 28)?;
    let id = &ext[..9];
    let name = encoder_name(id)?;
    let lame = id[..4].eq_ignore_ascii_case(b"LAME");
    // The settings, where the tag filled them in (LAME 3.90 on; others
    // leave them zero).
    let method = ext[9] & 0x0f;
    let lowpass = (lame && ext[10] != 0).then(|| ext[10] as u32 * 100);
    let preset = u16::from_be_bytes([ext[26], ext[27]]) & 0x7ff;
    let bitrate = ext[20];
    let mode = if lame { mode(method, preset, bitrate) } else { None };
    Some(Encoder { name, mode, lowpass })
}

/// The encoder's name from the tag's nine-byte id: "LAME3.100" is
/// "LAME 3.100"; FFmpeg's "Lavc61.19" / "Lavf" are "FFmpeg"; anything
/// else printable as written.
fn encoder_name(id: &[u8]) -> Option<String> {
    let s: String = id.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
    let s = s.trim();
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
        return None;
    }
    if s.len() >= 4 && s[..4].eq_ignore_ascii_case("LAME") {
        let v = s[4..].trim();
        return Some(if v.is_empty() { "LAME".into() } else { format!("LAME {v}") });
    }
    if s.starts_with("Lavc") || s.starts_with("Lavf") {
        return Some("FFmpeg".into());
    }
    Some(s.to_string())
}

/// The mode, from LAME's VBR method, preset and bitrate fields.
fn mode(method: u8, preset: u16, bitrate: u8) -> Option<String> {
    match method {
        // CBR (the bitrate is FORMAT's).
        1 | 8 => Some("CBR".into()),
        // ABR: the target (255 means 255 or more: the preset says).
        2 | 9 => {
            let kbps = if (8..=320).contains(&preset) { preset as u32 } else { bitrate as u32 };
            Some(if kbps > 0 { format!("ABR {kbps}") } else { "ABR".into() })
        }
        3..=6 => Some(match preset {
            410..=500 if preset % 10 == 0 => format!("V{}", (500 - preset) / 10),
            1000 => "preset r3mix".into(),
            1001 => "preset standard".into(),
            1002 => "preset extreme".into(),
            1003 => "preset insane".into(),
            1004 => "preset fast standard".into(),
            1005 => "preset fast extreme".into(),
            1006 => "preset medium".into(),
            1007 => "preset fast medium".into(),
            _ => "VBR".into(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first frame (MPEG-1 layer III, 44.1 kHz, stereo) carrying an
    /// info tag with `id` and the given method, lowpass, bitrate and
    /// preset, after an ID3v2 tag of `id3` body bytes.
    fn file(tag: &[u8; 4], id: &[u8; 9], method: u8, lowpass: u8, bitrate: u8, preset: u16, id3: usize) -> Vec<u8> {
        let mut b = Vec::new();
        if id3 > 0 {
            b.extend_from_slice(b"ID3\x04\x00\x00");
            b.extend((0..4).rev().map(|k| ((id3 >> (7 * k)) & 0x7f) as u8));
            b.extend(std::iter::repeat_n(0u8, id3));
        }
        b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]); // 128 kbps, 44.1 kHz, stereo
        b.extend(std::iter::repeat_n(0u8, 32)); // side information
        b.extend_from_slice(tag);
        b.extend_from_slice(&0x0000_000Fu32.to_be_bytes()); // frames, bytes, TOC, quality
        b.extend(std::iter::repeat_n(0u8, 4 + 4 + 100 + 4));
        let mut ext = [0u8; 36];
        ext[..9].copy_from_slice(id);
        ext[9] = 0x10 | method;
        ext[10] = lowpass;
        ext[20] = bitrate;
        ext[26..28].copy_from_slice(&preset.to_be_bytes());
        b.extend_from_slice(&ext);
        b.extend(std::iter::repeat_n(0u8, 300));
        b
    }

    #[test]
    fn lame_cbr() {
        let e = parse(&file(b"Info", b"LAME3.99r", 1, 205, 255, 320, 0)).unwrap();
        assert_eq!(e.text(), "LAME 3.99r \u{00b7} CBR \u{00b7} lowpass 20.5 kHz");
    }

    #[test]
    fn lame_v0_after_id3() {
        let e = parse(&file(b"Xing", b"LAME3.100", 5, 221, 0, 500, 5000)).unwrap();
        assert_eq!(e.text(), "LAME 3.100 \u{00b7} V0 \u{00b7} lowpass 22.1 kHz");
        let e = parse(&file(b"Xing", b"LAME3.100", 4, 190, 0, 480, 0)).unwrap();
        assert_eq!(e.mode.as_deref(), Some("V2"));
        let e = parse(&file(b"Xing", b"LAME3.97 ", 3, 190, 0, 1001, 0)).unwrap();
        assert_eq!(e.text(), "LAME 3.97 \u{00b7} preset standard \u{00b7} lowpass 19.0 kHz");
    }

    #[test]
    fn lame_abr() {
        let e = parse(&file(b"Xing", b"LAME3.100", 2, 180, 192, 192, 0)).unwrap();
        assert_eq!(e.mode.as_deref(), Some("ABR 192"));
    }

    #[test]
    fn ffmpeg_says_only_who() {
        let e = parse(&file(b"Info", b"Lavc61.19", 0, 0, 0, 0, 0)).unwrap();
        assert_eq!(e.text(), "FFmpeg");
        // A LAME-styled id with the settings left empty: just the name.
        let e = parse(&file(b"Info", b"Lame3.100", 0, 0, 0, 0, 0)).unwrap();
        assert_eq!(e.text(), "LAME 3.100");
    }

    #[test]
    fn no_tag_no_encoder() {
        let mut b = vec![0xFF, 0xFB, 0x90, 0x00];
        b.extend(std::iter::repeat_n(0u8, 400));
        assert_eq!(parse(&b), None);
        assert_eq!(parse(b"not an mp3 at all"), None);
    }
}

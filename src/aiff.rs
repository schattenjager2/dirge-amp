//! AIFF and AIFF-C, read here rather than by symphonia: its reader (0.5.5)
//! takes the sound chunk's length from after the chunk's 8-byte offset /
//! block-size header, so it reads 8 bytes past the audio (the next chunk's
//! header, decoded as a frame or two of noise) or, where the sound chunk
//! ends the file, loses the last packet at the end of the file. And it
//! skips the ID3 chunk the tags and cover live in.
//!
//! The format is simple: chunks with big-endian lengths, each padded to an
//! even length; COMM gives the channels, frame count, sample size and rate
//! (an 80-bit float); SSND holds the samples, big-endian and
//! left-justified in whole bytes. AIFF-C adds a compression type: the
//! uncompressed ones are read (NONE / twos, sowt little-endian, raw
//! unsigned 8-bit, in24 / in32, fl32 / fl64); the compressed ones (µ-law,
//! A-law, IMA ADPCM, ...) are refused, by name.

use std::io::{Read, Seek, SeekFrom};

/// How the samples are stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Signed integers, big-endian (AIFF; AIFF-C NONE, twos, in24, in32).
    IntBe,
    /// Signed integers, little-endian (AIFF-C sowt).
    IntLe,
    /// Unsigned 8-bit (AIFF-C raw).
    Uint8,
    F32Be,
    F64Be,
}

/// What an AIFF's chunks say.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    /// AIFF-C rather than AIFF.
    pub aifc: bool,
    pub channels: u16,
    /// Frames, as COMM says (or as many whole ones as SSND holds, if the
    /// file was cut short).
    pub frames: u64,
    /// The sample size COMM gives (bits; stored in whole bytes).
    pub bits: u16,
    pub rate: f64,
    pub kind: Kind,
    /// Where the samples start, and the ID3 chunk's body (offset, length).
    pub data_at: u64,
    pub id3: Option<(u64, u32)>,
}

impl Header {
    /// Bytes per sample as stored.
    pub fn sample_bytes(&self) -> usize {
        match self.kind {
            Kind::F32Be => 4,
            Kind::F64Be => 8,
            Kind::Uint8 => 1,
            _ => (self.bits as usize).div_ceil(8),
        }
    }

    pub fn frame_bytes(&self) -> usize {
        self.sample_bytes() * self.channels as usize
    }

    /// The sample format in symphonia's naming ("pcm_s24be", ...).
    pub fn codec(&self) -> String {
        let b = self.sample_bytes() * 8;
        match self.kind {
            Kind::IntBe => format!("pcm_s{b}be"),
            Kind::IntLe => format!("pcm_s{b}le"),
            Kind::Uint8 => "pcm_u8".into(),
            Kind::F32Be => "pcm_f32be".into(),
            Kind::F64Be => "pcm_f64be".into(),
        }
    }
}

/// An 80-bit IEEE extended float (COMM's sample rate).
pub fn ext80(b: &[u8]) -> f64 {
    let exp = (((b[0] & 0x7f) as i32) << 8) | b[1] as i32;
    let mant = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    let v = mant as f64 * 2f64.powi(exp - 16383 - 63);
    if b[0] & 0x80 != 0 { -v } else { v }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Walk the file's chunks (seeking past bodies) for its header.
pub fn header<R: Read + Seek>(r: &mut R) -> Result<Header, String> {
    let io = |e: std::io::Error| format!("aiff: {e}");
    let mut head = [0u8; 12];
    r.read_exact(&mut head).map_err(io)?;
    if &head[..4] != b"FORM" {
        return Err("aiff: not an IFF file".into());
    }
    let aifc = match &head[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Err("aiff: not AIFF or AIFF-C".into()),
    };
    let end = r.seek(SeekFrom::End(0)).map_err(io)?.min(8 + be32(&head[4..8]) as u64);
    let mut pos = 12u64;
    let mut comm: Option<(u16, u64, u16, f64, Kind)> = None;
    let mut ssnd: Option<(u64, u64)> = None;
    let mut id3 = None;
    while pos + 8 <= end {
        r.seek(SeekFrom::Start(pos)).map_err(io)?;
        let mut ch = [0u8; 8];
        r.read_exact(&mut ch).map_err(io)?;
        let len = be32(&ch[4..8]) as u64;
        let body = pos + 8;
        match &ch[..4] {
            b"COMM" => {
                let mut c = vec![0u8; len.min(64) as usize];
                r.read_exact(&mut c).map_err(io)?;
                if c.len() < 18 {
                    return Err("aiff: short COMM chunk".into());
                }
                let channels = u16::from_be_bytes([c[0], c[1]]);
                let frames = be32(&c[2..6]) as u64;
                let bits = u16::from_be_bytes([c[6], c[7]]);
                let rate = ext80(&c[8..18]);
                let kind = if aifc {
                    let t = c.get(18..22).ok_or("aiff: AIFF-C COMM without a compression type")?;
                    match t {
                        b"NONE" | b"twos" | b"in24" | b"in32" => Kind::IntBe,
                        b"sowt" => Kind::IntLe,
                        b"raw " => Kind::Uint8,
                        b"fl32" | b"FL32" => Kind::F32Be,
                        b"fl64" | b"FL64" => Kind::F64Be,
                        t => return Err(format!("aiff: compressed AIFF-C ({}) isn't supported", String::from_utf8_lossy(t).trim())),
                    }
                } else {
                    Kind::IntBe
                };
                comm = Some((channels, frames, bits, rate, kind));
            }
            b"SSND" => {
                let mut s = [0u8; 8];
                r.read_exact(&mut s).map_err(io)?;
                let offset = be32(&s[..4]) as u64;
                // The samples: after the offset / block size words and the
                // offset itself, to the end of the chunk (or the file).
                let start = body + 8 + offset;
                ssnd = Some((start, (body + len).min(end).saturating_sub(start)));
            }
            b"ID3 " | b"id3 " => id3 = Some((body, len as u32)),
            _ => {}
        }
        pos = body + len + (len & 1);
    }
    let (channels, frames, bits, rate, kind) = comm.ok_or("aiff: no COMM chunk")?;
    if channels == 0 || rate <= 0.0 {
        return Err("aiff: no channels, or no sample rate".into());
    }
    let mut h = Header { aifc, channels, frames, bits, rate, kind, data_at: 0, id3 };
    if !matches!(kind, Kind::F32Be | Kind::F64Be | Kind::Uint8) && !(1..=32).contains(&bits) {
        return Err(format!("aiff: {bits}-bit samples"));
    }
    match ssnd {
        Some((at, avail)) => {
            h.data_at = at;
            h.frames = h.frames.min(avail / h.frame_bytes() as u64);
        }
        // No sound chunk: allowed when there are no frames.
        None if frames == 0 => {}
        None => return Err("aiff: no SSND chunk".into()),
    }
    Ok(h)
}

/// Read `h`'s samples as interleaved stereo f32 (mono doubled; past two
/// channels, the first two), as the other formats are decoded.
pub fn samples<R: Read + Seek>(r: &mut R, h: &Header) -> Result<Vec<f32>, String> {
    let io = |e: std::io::Error| format!("aiff: {e}");
    r.seek(SeekFrom::Start(h.data_at)).map_err(io)?;
    let (sb, fb, ch) = (h.sample_bytes(), h.frame_bytes(), h.channels as usize);
    let mut out = Vec::with_capacity(h.frames as usize * 2);
    let mut buf = vec![0u8; fb * 16384];
    let mut left = h.frames as usize;
    let sample = |b: &[u8]| -> f32 {
        match h.kind {
            Kind::IntBe | Kind::IntLe => {
                // Left-justified in whole bytes: read the full width.
                let mut v: i64 = 0;
                for i in 0..sb {
                    let byte = if h.kind == Kind::IntBe { b[i] } else { b[sb - 1 - i] };
                    v = (v << 8) | byte as i64;
                }
                let w = 8 * sb as u32;
                let v = (v << (64 - w)) >> (64 - w);
                (v as f64 / (1u64 << (w - 1)) as f64) as f32
            }
            Kind::Uint8 => (b[0] as f32 - 128.0) / 128.0,
            Kind::F32Be => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            Kind::F64Be => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        }
    };
    while left > 0 {
        let n = left.min(buf.len() / fb);
        r.read_exact(&mut buf[..n * fb]).map_err(io)?;
        for f in buf[..n * fb].chunks_exact(fb) {
            let l = sample(&f[..sb]);
            let rr = if ch > 1 { sample(&f[sb..2 * sb]) } else { l };
            out.extend_from_slice(&[l, rr]);
        }
        left -= n;
    }
    Ok(out)
}

/// The ID3 chunk's body, if there is one.
pub fn id3_bytes<R: Read + Seek>(r: &mut R, h: &Header) -> Option<Vec<u8>> {
    let (at, len) = h.id3?;
    r.seek(SeekFrom::Start(at)).ok()?;
    let mut b = vec![0u8; len as usize];
    r.read_exact(&mut b).ok()?;
    Some(b)
}

pub fn is_aiff(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_lowercase().as_str(), "aif" | "aiff" | "aifc"))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Cursor;

    pub fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend((body.len() as u32).to_be_bytes());
        c.extend(body);
        if body.len() % 2 == 1 {
            c.push(0);
        }
        c
    }

    /// An 80-bit float for a whole-number rate.
    fn rate80(r: u32) -> [u8; 10] {
        let e = 31 - r.leading_zeros();
        let mut b = [0u8; 10];
        b[..2].copy_from_slice(&((16383 + e) as u16).to_be_bytes());
        b[2..].copy_from_slice(&((r as u64) << (63 - e)).to_be_bytes());
        b
    }

    pub fn comm(ch: u16, frames: u32, bits: u16, rate: u32, compression: Option<&[u8; 4]>) -> Vec<u8> {
        let mut c = ch.to_be_bytes().to_vec();
        c.extend(frames.to_be_bytes());
        c.extend(bits.to_be_bytes());
        c.extend(rate80(rate));
        if let Some(t) = compression {
            c.extend(t);
            c.extend([0, 0]); // an empty name (pascal string, padded)
        }
        c
    }

    /// A file of `chunks` (AIFF-C if `aifc`).
    pub fn form(aifc: bool, chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = if aifc { b"AIFC".to_vec() } else { b"AIFF".to_vec() };
        for c in chunks {
            body.extend(c);
        }
        let mut f = b"FORM".to_vec();
        f.extend((body.len() as u32).to_be_bytes());
        f.extend(body);
        f
    }

    fn ssnd(data: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 8];
        b.extend(data);
        chunk(b"SSND", &b)
    }

    fn read(file: &[u8]) -> Result<(Header, Vec<f32>), String> {
        let mut c = Cursor::new(file);
        let h = header(&mut c)?;
        let s = samples(&mut c, &h)?;
        Ok((h, s))
    }

    #[test]
    fn rates() {
        for r in [8000, 44100, 48000, 88200, 96000, 192000] {
            assert_eq!(ext80(&rate80(r)), r as f64);
        }
        // As written by real files: 44.1 kHz.
        assert_eq!(ext80(&[0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]), 44100.0);
    }

    #[test]
    fn exactly_the_frames_comm_gives_with_a_chunk_after() {
        // 16-bit stereo, 3 frames, then an ID3 chunk (the layout symphonia
        // reads 8 bytes too far in).
        let data: Vec<u8> = [0x4000i16, -0x4000, 0x7fff, -0x8000, 0, 1].iter().flat_map(|v| v.to_be_bytes()).collect();
        let file = form(false, &[chunk(b"COMT", b"odd"), chunk(b"COMM", &comm(2, 3, 16, 44100, None)), ssnd(&data), chunk(b"ID3 ", b"ID3\x04\0\0\0\0\0\0")]);
        let (h, s) = read(&file).unwrap();
        assert_eq!((h.frames, h.channels, h.bits, h.rate, h.kind), (3, 2, 16, 44100.0, Kind::IntBe));
        assert_eq!(h.codec(), "pcm_s16be");
        assert_eq!(s, vec![0.5, -0.5, 32767.0 / 32768.0, -1.0, 0.0, 1.0 / 32768.0]);
        assert!(h.id3.is_some());
    }

    #[test]
    fn sound_chunk_last_keeps_every_frame() {
        let data: Vec<u8> = (0..1000i16).flat_map(|v| v.to_be_bytes()).collect();
        let file = form(false, &[chunk(b"COMM", &comm(1, 1000, 16, 48000, None)), ssnd(&data)]);
        let (h, s) = read(&file).unwrap();
        assert_eq!(h.frames, 1000);
        // Mono, doubled; the last frame is there.
        assert_eq!(s.len(), 2000);
        assert_eq!(s[1998], 999.0 / 32768.0);
        assert_eq!(s[1999], 999.0 / 32768.0);
    }

    #[test]
    fn depths_and_aifc_kinds() {
        // 24-bit: 0x400000 is half scale; a 20-bit file stores its samples
        // left-justified in 3 bytes, read the same way.
        let (h, s) = read(&form(false, &[chunk(b"COMM", &comm(1, 1, 24, 44100, None)), ssnd(&[0x40, 0, 0])])).unwrap();
        assert_eq!((h.sample_bytes(), s[0]), (3, 0.5));
        let (h, s) = read(&form(false, &[chunk(b"COMM", &comm(1, 1, 20, 44100, None)), ssnd(&[0xc0, 0, 0])])).unwrap();
        assert_eq!((h.bits, h.sample_bytes(), s[0]), (20, 3, -0.5));
        // 8-bit AIFF is signed.
        let (_, s) = read(&form(false, &[chunk(b"COMM", &comm(1, 1, 8, 44100, None)), ssnd(&[0x80])])).unwrap();
        assert_eq!(s[0], -1.0);
        // AIFF-C: sowt (little-endian), fl32, raw (unsigned 8-bit).
        let (h, s) = read(&form(true, &[chunk(b"COMM", &comm(1, 1, 16, 44100, Some(b"sowt"))), ssnd(&0x4000i16.to_le_bytes())])).unwrap();
        assert_eq!((h.kind, h.codec().as_str(), s[0]), (Kind::IntLe, "pcm_s16le", 0.5));
        let (h, s) = read(&form(true, &[chunk(b"COMM", &comm(1, 1, 32, 44100, Some(b"fl32"))), ssnd(&(-0.25f32).to_be_bytes())])).unwrap();
        assert_eq!((h.kind, s[0]), (Kind::F32Be, -0.25));
        let (_, s) = read(&form(true, &[chunk(b"COMM", &comm(1, 1, 8, 44100, Some(b"raw "))), ssnd(&[0xc0])])).unwrap();
        assert_eq!(s[0], 0.5);
        // Compressed AIFF-C is refused, by name.
        let e = read(&form(true, &[chunk(b"COMM", &comm(1, 1, 16, 44100, Some(b"ulaw"))), ssnd(&[0])])).unwrap_err();
        assert!(e.contains("ulaw"), "{e}");
    }

    #[test]
    fn cut_short_reads_what_is_there() {
        // COMM says 10 frames; SSND holds 4 (a truncated download).
        let data: Vec<u8> = (0..8i16).flat_map(|v| v.to_be_bytes()).collect();
        let file = form(false, &[chunk(b"COMM", &comm(2, 10, 16, 44100, None)), ssnd(&data)]);
        let (h, s) = read(&file).unwrap();
        assert_eq!((h.frames, s.len()), (4, 8));
        assert!(header(&mut Cursor::new(b"RIFF\0\0\0\0WAVE".to_vec())).is_err());
    }
}

/// DIRGE_AIFF=path cargo test --release real_aiff -- --ignored --nocapture:
/// a real file's samples, summarized, to check against another reader.
#[cfg(test)]
#[test]
#[ignore]
fn real_aiff() {
    let p = std::env::var("DIRGE_AIFF").expect("DIRGE_AIFF");
    let t = crate::audio::decode(std::path::Path::new(&p)).unwrap();
    let s = &t.samples;
    let n = s.len() / 2;
    let peak = s.iter().fold(0f32, |m, v| m.max(v.abs()));
    let sum: f64 = s.iter().map(|&v| v as f64).sum();
    println!("frames {n} first {:?} last {:?} peak {peak} sum {sum:.6}", &s[..4], &s[s.len() - 4..]);
}

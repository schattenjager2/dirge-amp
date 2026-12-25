//! Decoding (symphonia) and playback (cpal) with a sample-accurate clock.
//!
//! The whole track is decoded into memory as interleaved stereo f32. The audio
//! callback reads straight from that buffer and publishes where it is; the
//! renderer uses that to know exactly which samples are reaching the speakers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// A fully decoded track: interleaved stereo (L, R, L, R, ...).
pub struct Track {
    pub name: String,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
    pub info: FileInfo,
}

/// What the file itself says about how it was stored, as read by the decoder.
#[derive(Clone, Default, Debug)]
pub struct FileInfo {
    /// Container, from the file extension: "WAV", "MP3", "FLAC", ...
    pub container: String,
    /// Decoder's codec name, e.g. "pcm_s24le", "pcm_f32le", "mp3", "flac".
    pub codec: String,
    pub bits: Option<u32>,
    /// Channels in the file (playback uses the first two; mono is doubled).
    pub channels: usize,
    /// Compressed formats: average bitrate over all audio packets (kbit/s),
    /// and whether packet sizes vary (VBR) beyond CBR's padding byte.
    pub kbps: Option<(f64, bool)>,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// The album, as tagged (never guessed from folder names).
    pub album: Option<String>,
    /// The year it's tagged with: the release date's (DATE / YEAR, ID3
    /// TDRC / TYER), else the original date's.
    pub year: Option<u32>,
    /// MP3: the encoder and its settings, from the info tag (see lame.rs).
    pub encoder: Option<crate::lame::Encoder>,
    /// The audio itself, in the file: every packet of the track's audio
    /// as the container hands it to the decoder (bytes). The rest of the
    /// file is container and tags.
    pub audio_bytes: u64,
}

/// The year at the head of a date tag ("2024", "2024-03-01"), if it's a
/// plausible one.
pub fn tag_year(v: &str) -> Option<u32> {
    let y: String = v.trim().chars().take(4).collect();
    let n: u32 = y.parse().ok().filter(|_| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()))?;
    (1000..=2999).contains(&n).then_some(n)
}

impl FileInfo {
    /// e.g. "24-bit PCM", "32-bit float", "16-bit", "ALAC 16-bit", "320 kbps",
    /// "VBR 245 kbps".
    pub fn encoding(&self) -> String {
        let pcm = self.codec.starts_with("pcm");
        let float = self.codec.starts_with("pcm_f");
        // Lossless formats state a bit depth; lossy ones only a bitrate.
        match (self.bits, self.kbps) {
            (Some(b), _) if float => format!("{b}-bit float"),
            (Some(b), _) if pcm => format!("{b}-bit PCM"),
            // (An .m4a's container says nothing of its codec: say it's ALAC.)
            (Some(b), _) if self.codec == "alac" => format!("ALAC {b}-bit"),
            (Some(b), _) => format!("{b}-bit"),
            (None, Some((k, vbr))) => format!("{}{:.0} kbps", if vbr { "VBR " } else { "" }, k),
            _ => self.codec.to_uppercase(),
        }
    }

    pub fn channel_name(&self) -> String {
        match self.channels {
            0 => "—".into(),
            1 => "Mono".into(),
            2 => "Stereo".into(),
            n => format!("{n} ch"),
        }
    }

    /// "Artist — Title" from tags when present, else `fallback`.
    pub fn display_title(&self, fallback: &str) -> String {
        match (&self.artist, &self.title) {
            (Some(a), Some(t)) => format!("{a} \u{2014} {t}"),
            (None, Some(t)) => t.clone(),
            _ => fallback.to_string(),
        }
    }
}

impl Track {
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Stereo frame at integer index, zero outside the track.
    #[inline]
    pub fn frame(&self, i: i64) -> (f32, f32) {
        if i < 0 || i as usize >= self.frames() {
            return (0.0, 0.0);
        }
        let j = i as usize * 2;
        (self.samples[j], self.samples[j + 1])
    }
}

/// An AIFF's tags: its ID3 chunk (where Bandcamp, iTunes and most taggers
/// put the title, artist, album, year and cover), read with the same ID3
/// reader as an MP3's. None: not an AIFF, or no ID3 chunk.
pub fn aiff_id3(path: &Path) -> Option<symphonia::core::meta::MetadataRevision> {
    if !crate::aiff::is_aiff(path) {
        return None;
    }
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let h = crate::aiff::header(&mut f).ok()?;
    read_id3(&crate::aiff::id3_bytes(&mut f, &h)?)
}

/// An ID3v2 tag (from its "ID3" header on).
fn read_id3(bytes: &[u8]) -> Option<symphonia::core::meta::MetadataRevision> {
    let mut meta = symphonia::core::meta::MetadataBuilder::new();
    symphonia_metadata::id3v2::read_id3v2(&mut symphonia::core::io::BufReader::new(bytes), &mut meta).ok()?;
    Some(meta.metadata())
}

/// Fill `info`'s title, artist, album and year from `tags` (later tags
/// win), returning the disc and track numbers.
fn apply_tags(info: &mut FileInfo, tags: &[symphonia::core::meta::Tag]) -> (Option<u32>, Option<u32>) {
    let (mut disc, mut number) = (None, None);
    for t in tags {
        use symphonia::core::meta::StandardTagKey as K;
        // RIFF INFO strings carry NUL terminators and padding.
        let v: String = t.value.to_string().chars().filter(|c| !c.is_control()).collect();
        let v = v.trim().to_string();
        if v.is_empty() {
            continue;
        }
        match t.std_key {
            Some(K::TrackTitle) => info.title = Some(v),
            Some(K::Artist) => info.artist = Some(v),
            Some(K::Album) => info.album = Some(v),
            Some(K::Date) => info.year = tag_year(&v).or(info.year),
            Some(K::OriginalDate) if info.year.is_none() => info.year = tag_year(&v),
            Some(K::TrackNumber) => number = tag_number(&v),
            Some(K::DiscNumber) => disc = tag_number(&v),
            _ => {}
        }
    }
    (disc, number)
}

/// An AIFF / AIFF-C, read by aiff.rs (see there for why), its tags from
/// its ID3 chunk.
fn decode_aiff(path: &Path) -> Result<Track, String> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path).map_err(|e| format!("open: {e}"))?);
    let h = crate::aiff::header(&mut f)?;
    let samples = crate::aiff::samples(&mut f, &h)?;
    let mut info = FileInfo {
        container: if h.aifc { "AIFC".into() } else { "AIFF".into() },
        codec: h.codec(),
        bits: Some(match h.kind {
            crate::aiff::Kind::F32Be => 32,
            crate::aiff::Kind::F64Be => 64,
            crate::aiff::Kind::Uint8 => 8,
            _ => h.bits as u32,
        }),
        channels: h.channels as usize,
        audio_bytes: h.frames * h.frame_bytes() as u64,
        ..Default::default()
    };
    if let Some(rev) = crate::aiff::id3_bytes(&mut f, &h).and_then(|b| read_id3(&b)) {
        apply_tags(&mut info, rev.tags());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Track { name, sample_rate: h.rate.round() as u32, samples, info })
}

pub fn decode(path: &Path) -> Result<Track, String> {
    if crate::aiff::is_aiff(path) {
        return decode_aiff(path);
    }
    let file = std::fs::File::open(path).map_err(|e| format!("open: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        // Gapless: the reader marks MP3/AAC encoder delay and padding, and
        // the decoder trims it, so the track starts and ends where the
        // original audio did.
        .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .map_err(|e| format!("unsupported format: {e}"))?;
    let mut probed = probed;
    let mut tags: Vec<symphonia::core::meta::Tag> = Vec::new();
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current().cloned()) {
        tags.extend(rev.tags().iter().cloned());
    }
    let mut format = probed.format;
    if let Some(rev) = format.metadata().current() {
        tags.extend(rev.tags().iter().cloned());
    }
    let track = format
        .default_track()
        .ok_or("no audio track")?
        .clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("unsupported codec: {e}"))?;
    let sample_rate = track.codec_params.sample_rate.ok_or("unknown sample rate")?;

    let params = &track.codec_params;
    let codec = symphonia::default::get_codecs()
        .get_codec(params.codec)
        .map(|d| d.short_name.to_string())
        .unwrap_or_default();
    let mut info = FileInfo {
        container: path.extension().and_then(|e| e.to_str()).map(|e| e.to_uppercase()).unwrap_or_default(),
        bits: params.bits_per_sample,
        channels: params.channels.map_or(0, |c| c.count()),
        codec,
        ..Default::default()
    };
    if info.container == "MP3" {
        info.encoder = crate::lame::read(path);
    }
    // ALAC states its bit depth only in its configuration (the "magic
    // cookie", 24 or 48 bytes; the depth is its sixth byte).
    if info.bits.is_none() && params.codec == symphonia::core::codecs::CODEC_TYPE_ALAC {
        info.bits = params.extra_data.as_deref().filter(|c| c.len() == 24 || c.len() == 48).map(|c| c[5] as u32);
    }
    // Later tags (the container's own) win over earlier ones.
    apply_tags(&mut info, &tags);
    let mut packet_sizes: Vec<u32> = Vec::new();

    let mut out: Vec<f32> = Vec::new();
    if let Some(n) = track.codec_params.n_frames {
        out.reserve(n as usize * 2);
    }
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(format!("read: {e}")),
        };
        if packet.track_id() != track.id {
            continue;
        }
        packet_sizes.push(packet.buf().len() as u32);
        info.audio_bytes += packet.buf().len() as u64;
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt frame
            Err(e) => return Err(format!("decode: {e}")),
        };
        let spec = *decoded.spec();
        let ch = spec.channels.count();
        if info.channels == 0 {
            info.channels = ch;
        }
        let sb = buf.get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, spec));
        if sb.capacity() < decoded.capacity() * ch {
            *sb = SampleBuffer::new(decoded.capacity() as u64, spec);
        }
        sb.copy_interleaved_ref(decoded);
        let s = sb.samples();
        match ch {
            1 => s.iter().for_each(|&v| out.extend_from_slice(&[v, v])),
            _ => s.chunks_exact(ch).for_each(|f| out.extend_from_slice(&[f[0], f[1]])),
        }
    }

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let secs = out.len() as f64 / 2.0 / sample_rate as f64;
    if !info.codec.starts_with("pcm") && secs > 0.0 && !packet_sizes.is_empty() {
        let total: u64 = packet_sizes.iter().map(|&n| n as u64).sum();
        // CBR frames differ only by a padding byte; look past outliers
        // (e.g. a short final frame) at the middle 90% of packet sizes.
        let mut sorted = packet_sizes.clone();
        sorted.sort_unstable();
        let q = |f: f64| sorted[((sorted.len() - 1) as f64 * f) as usize];
        let vbr = q(0.95) - q(0.05) > 2;
        info.kbps = Some((total as f64 * 8.0 / secs / 1000.0, vbr));
    }
    Ok(Track { name, sample_rate, samples: out, info })
}

/// One track on a tape: what the shift-free "tape pane" lists.
#[derive(Clone, Debug)]
pub struct TapeEntry {
    pub path: PathBuf,
    /// Title from tags, else the file name without extension.
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub secs: Option<f64>,
    /// The file's size on disk (bytes).
    pub bytes: Option<u64>,
    disc: Option<u32>,
    number: Option<u32>,
}

const AUDIO_EXTS: [&str; 8] = ["wav", "wave", "aif", "aiff", "aifc", "flac", "mp3", "m4a"];

/// Leading number of a tag like "3", "03" or "3/12".
fn tag_number(v: &str) -> Option<u32> {
    let d: String = v.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// An AIFF's tape entry, from its header and ID3 chunk.
fn probe_aiff(path: &Path) -> Option<TapeEntry> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let h = crate::aiff::header(&mut f).ok()?;
    let mut info = FileInfo::default();
    let (disc, number) = match crate::aiff::id3_bytes(&mut f, &h).and_then(|b| read_id3(&b)) {
        Some(rev) => apply_tags(&mut info, rev.tags()),
        None => (None, None),
    };
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let bytes = std::fs::metadata(path).ok().map(|m| m.len());
    Some(TapeEntry {
        path: path.to_path_buf(),
        title: info.title.unwrap_or(stem),
        artist: info.artist,
        album: info.album,
        secs: Some(h.frames as f64 / h.rate),
        bytes,
        disc,
        number,
    })
}

/// Read a file's tags and length without decoding it. `None` if it isn't
/// audio symphonia can open.
/// Why a file isn't on the tape.
#[derive(Debug, PartialEq)]
pub enum Skip {
    /// Not named as audio (a cover, a cue sheet, notes): nothing to say.
    NotAudio,
    /// Named as audio, but not playable here, for this reason.
    Unplayable(String),
}

/// A file as a tape entry, or why it can't be one.
pub fn probe(path: &Path) -> Result<TapeEntry, Skip> {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).ok_or(Skip::NotAudio)?;
    if !AUDIO_EXTS.contains(&ext.as_str()) {
        return Err(Skip::NotAudio);
    }
    let why = |w: &str| Skip::Unplayable(w.to_string());
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(why("not found")),
        Err(_) => return Err(why("can't be read")),
        Ok(m) if m.len() == 0 => return Err(why("is empty (0 bytes)")),
        Ok(_) => {}
    }
    if crate::aiff::is_aiff(path) {
        return probe_aiff(path).ok_or_else(|| why("isn't AIFF this can read"));
    }
    probe_other(path, &ext).map_err(why)
}

fn probe_other(path: &Path, ext: &str) -> Result<TapeEntry, &'static str> {
    const DAMAGED: &str = "can't be read (damaged?)";
    let file = std::fs::File::open(path).map_err(|_| "can't be read")?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let mut probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .map_err(|_| DAMAGED)?;
    let mut tags: Vec<symphonia::core::meta::Tag> = Vec::new();
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current().cloned()) {
        tags.extend(rev.tags().iter().cloned());
    }
    let mut format = probed.format;
    if let Some(rev) = format.metadata().current() {
        tags.extend(rev.tags().iter().cloned());
    }
    let params = &format.default_track().ok_or(DAMAGED)?.codec_params;
    // A container this can open around a codec it can't decode (an .m4a of
    // AAC) isn't playable: it stays off the tape.
    if symphonia::default::get_codecs().get_codec(params.codec).is_none() {
        return Err(if params.codec == symphonia::core::codecs::CODEC_TYPE_AAC { "is AAC (not played)" } else { "is in a codec not played" });
    }
    let secs = match (params.n_frames, params.sample_rate) {
        (Some(n), Some(sr)) if sr > 0 => Some(n as f64 / sr as f64),
        _ => None,
    };
    let mut info = FileInfo::default();
    let (disc, number) = apply_tags(&mut info, &tags);
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let title = if info.title.is_some() { info.title.clone().unwrap() } else { stem };
    let bytes = std::fs::metadata(path).ok().map(|m| m.len());
    Ok(TapeEntry { path: path.to_path_buf(), title, artist: info.artist, album: info.album, secs, bytes, disc, number })
}

/// Compare strings with runs of digits compared as numbers ("2" < "10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let run = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (ra, rb) = (run(&mut a), run(&mut b));
                let (ta, tb) = (ra.trim_start_matches('0'), rb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then(ta.cmp(tb)).then(ra.len().cmp(&rb.len()));
                if o.is_ne() {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o.is_ne() {
                    return o;
                }
                a.next();
                b.next();
            }
        }
    }
}

/// A tape from dropped paths: playlists (.m3u / .m3u8) contribute their
/// entries in the playlist's own order, first; folders contribute their
/// audio files (not recursively). The files and folders are ordered by disc
/// and track-number tags when every file has a track number, else by file
/// name with numbers compared as numbers. The order things were selected or
/// dragged in plays no part.
/// A tape, and the audio files that didn't make it on (with why).
pub struct TapeBuilt {
    pub tape: Vec<TapeEntry>,
    pub skipped: Vec<(PathBuf, String)>,
}

pub fn tape_from(paths: &[PathBuf]) -> TapeBuilt {
    let mut skipped = Vec::new();
    let mut bad_lists = Vec::new();
    let mut take = |p: &PathBuf| match probe(p) {
        Ok(e) => Some(e),
        Err(Skip::Unplayable(w)) => {
            skipped.push((p.clone(), w));
            None
        }
        Err(Skip::NotAudio) => None,
    };
    // Dropped playlists play in their own order, ahead of any loose files
    // (sorted as below). Several playlists go in name order. Playlists
    // inside a dropped folder are ignored: albums often carry one that
    // just repeats their files.
    let mut lists: Vec<&PathBuf> = paths.iter().filter(|p| p.is_file() && crate::shortlist::is_playlist(p)).collect();
    lists.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let mut listed = Vec::new();
    for l in lists {
        match crate::shortlist::playlist_paths(l) {
            Ok(ps) => {
                let n = ps.len();
                let found: Vec<TapeEntry> = ps.iter().filter_map(&mut take).collect();
                if found.len() < n {
                    eprintln!("{}: {} of {n} entries not found or not playable", l.display(), n - found.len());
                }
                listed.extend(found);
            }
            Err(e) => {
                eprintln!("{}: {e}", l.display());
                bad_lists.push((l.clone(), "can't be read".to_string()));
            }
        }
    }
    let mut files = Vec::new();
    for p in paths.iter().filter(|p| !crate::shortlist::is_playlist(p)) {
        if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(p) {
                files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_file()));
            }
        } else {
            files.push(p.clone());
        }
    }
    let mut tape: Vec<TapeEntry> = files.iter().filter_map(&mut take).collect();
    let name = |e: &TapeEntry| e.path.to_string_lossy().into_owned();
    if !tape.is_empty() && tape.iter().all(|e| e.number.is_some()) {
        tape.sort_by(|a, b| {
            (a.disc.unwrap_or(1), a.number).cmp(&(b.disc.unwrap_or(1), b.number)).then_with(|| natural_cmp(&name(a), &name(b)))
        });
    } else {
        tape.sort_by(|a, b| natural_cmp(&name(a), &name(b)));
    }
    listed.extend(tape);
    skipped.extend(bad_lists);
    for (p, w) in &skipped {
        eprintln!("left off the tape: {} {w}", p.display());
    }
    TapeBuilt { tape: listed, skipped }
}

/// Snapshot published by the audio callback each time it runs.
#[derive(Clone, Copy)]
struct ClockSnap {
    /// Track position (frames) of the first sample written in that callback.
    pos: f64,
    /// When the callback ran.
    at: Instant,
    /// Seconds between the callback and those samples reaching the DAC.
    latency: f64,
    /// Platter speed at that moment (1 = normal; negative = backwards).
    speed: f64,
    /// Which track `pos` is in: bumped each time the callback moves on to a
    /// queued track.
    generation: u64,
}

struct Shared {
    playing: AtomicBool,
    /// A needle drop that sets the record turning when it's taken (a new
    /// tape into a deck that ran out, not one paused by hand).
    drop_play: AtomicBool,
    /// Varispeed: the speed the motor holds the platter at while playing
    /// (f64 bits; 1 = normal, negative = reverse).
    varispeed: AtomicU64,
    /// Listening level: the gain the output is brought to (linear, f64
    /// bits; 1 = unity, bit-exact) and how long the change takes (s, f64
    /// bits). See Deck::gain.
    gain: AtomicU64,
    gain_ramp: AtomicU64,
    /// The mode switch: both speakers get (L + R) / 2. See Deck::mono.
    mono: AtomicBool,
    /// Pending seek target as f64 bits; u64::MAX means none.
    seek: AtomicU64,
    /// Set: the platter goes straight to the motor's speed at the next
    /// buffer (a locate: whatever a throw left it doing is cancelled).
    settle: AtomicBool,
    /// Winding (a held arrow key): the speed the wind motor pulls the tape
    /// up to (f64 bits, signed; 0 = not winding), and whether the tape is
    /// lifted off the heads (fast wind: silent).
    wind: AtomicU64,
    lifted: AtomicBool,
    /// The heads are off the tape (lifted, or still waiting to come down
    /// until it's slow enough to read): nothing reaches the speakers.
    heads_up: AtomicBool,
    /// There's a track before this one on the tape: played backwards, the
    /// record waits at its start for it (at the edge) instead of stopping.
    more_behind: AtomicBool,
    /// Where winding has run the tape up against the end of its track with
    /// nothing queued past it: -1 at the start, +1 at the end, 0 not.
    edge: AtomicI8,
    clock: Mutex<ClockSnap>,
    /// Track to continue into, sample-for-sample, when the current one ends
    /// (same sample rate only).
    next: Mutex<Option<Arc<Track>>>,
    /// Track to continue back into, sample-for-sample from its end, when
    /// the record runs backwards past the current one's start (same rate).
    prev: Mutex<Option<Arc<Track>>>,
    /// Which way the callback last carried on into a queued track (true:
    /// back into `prev`), for reading positions across the handover.
    went_back: AtomicBool,
    /// Tracks the callback has let go of, for the app to free (see
    /// Deck::retire, Player::sweep).
    graveyard: Mutex<Vec<Arc<Track>>>,
    /// A needle drop onto another track at the stream's rate: (track,
    /// frame), taken up at the start of the next buffer.
    drop: Mutex<Option<(Arc<Track>, f64)>>,
    /// The track the callback is playing now, with its generation.
    current: Mutex<(u64, Arc<Track>)>,
    /// A hand is on the record: the platter follows `hand` instead of the
    /// motor.
    grab: AtomicBool,
    /// Where the hand holds the record (frames of the track named last,
    /// by its address: across a splice the callback may be on a
    /// neighbour already), its velocity (frames/s), and when that was
    /// measured.
    hand: Mutex<(f64, f64, Instant, usize)>,
    stats: StreamStats,
}


/// What the audio callback measures about its own running, for the
/// sys-info pane: lock-free, so the callback never waits on the reader.
/// Min / max and work figures cover the window since the last `take`.
pub struct StreamStats {
    callbacks: AtomicU64,
    frames_min: AtomicU32,
    frames_max: AtomicU32,
    /// The output delay ALSA reported at each callback (µs).
    delay_min_us: AtomicU32,
    delay_max_us: AtomicU32,
    /// Time spent in the callback, and the audio time it produced (ns).
    busy_ns: AtomicU64,
    audio_ns: AtomicU64,
    /// The largest share of real time one callback took (parts per
    /// million of the audio it produced).
    peak_load_ppm: AtomicU32,
    /// Callbacks that found the output buffer empty (ALSA reported no
    /// delay left: the sound ran out before more arrived), counted once
    /// the stream has first filled.
    empty: AtomicU64,
    primed: AtomicBool,
}

/// One reading of StreamStats.
#[derive(Clone, Copy, Debug, Default)]
pub struct StatsWindow {
    /// Since the stream opened.
    pub callbacks: u64,
    pub empty: u64,
    /// Whether ALSA has reported any delay at all: some paths (PipeWire's
    /// ALSA plugin) report none, and then an empty buffer can't be seen.
    pub reports_delay: bool,
    /// This window (None: no callback ran in it).
    pub frames: Option<(u32, u32)>,
    pub delay_ms: Option<(f64, f64)>,
    /// Callback work as a share of real time: average, and the worst
    /// single callback.
    pub load: Option<(f64, f64)>,
}

impl StreamStats {
    fn new() -> Self {
        Self {
            callbacks: AtomicU64::new(0),
            frames_min: AtomicU32::new(u32::MAX),
            frames_max: AtomicU32::new(0),
            delay_min_us: AtomicU32::new(u32::MAX),
            delay_max_us: AtomicU32::new(0),
            busy_ns: AtomicU64::new(0),
            audio_ns: AtomicU64::new(0),
            peak_load_ppm: AtomicU32::new(0),
            empty: AtomicU64::new(0),
            primed: AtomicBool::new(false),
        }
    }

    /// A callback that wrote `frames` frames at `rate`, `delay` s ahead of
    /// the speaker, in `busy`.
    fn record(&self, frames: usize, rate: f64, delay: f64, busy: Duration) {
        let r = Ordering::Relaxed;
        self.callbacks.fetch_add(1, r);
        let f = frames as u32;
        self.frames_min.fetch_min(f, r);
        self.frames_max.fetch_max(f, r);
        let us = (delay * 1e6).round().clamp(0.0, u32::MAX as f64) as u32;
        self.delay_min_us.fetch_min(us, r);
        self.delay_max_us.fetch_max(us, r);
        if us > 0 {
            self.primed.store(true, r);
        } else if self.primed.load(r) {
            self.empty.fetch_add(1, r);
        }
        let audio = frames as f64 / rate;
        let busy_ns = busy.as_nanos() as u64;
        self.busy_ns.fetch_add(busy_ns, r);
        self.audio_ns.fetch_add((audio * 1e9) as u64, r);
        if audio > 0.0 {
            let ppm = (busy.as_secs_f64() / audio * 1e6).min(u32::MAX as f64) as u32;
            self.peak_load_ppm.fetch_max(ppm, r);
        }
    }

    /// Read this window's figures and start the next.
    pub fn take(&self) -> StatsWindow {
        let r = Ordering::Relaxed;
        let (fmin, fmax) = (self.frames_min.swap(u32::MAX, r), self.frames_max.swap(0, r));
        let (dmin, dmax) = (self.delay_min_us.swap(u32::MAX, r), self.delay_max_us.swap(0, r));
        let (busy, audio) = (self.busy_ns.swap(0, r), self.audio_ns.swap(0, r));
        let peak = self.peak_load_ppm.swap(0, r);
        let ran = fmin != u32::MAX;
        StatsWindow {
            callbacks: self.callbacks.load(r),
            empty: self.empty.load(r),
            reports_delay: self.primed.load(r),
            frames: ran.then_some((fmin, fmax)),
            delay_ms: ran.then_some((dmin as f64 / 1000.0, dmax as f64 / 1000.0)),
            load: (ran && audio > 0).then(|| (busy as f64 / audio as f64, peak as f64 / 1e6)),
        }
    }
}

impl Shared {
    fn new(track: Arc<Track>, varispeed: f64, gain: f64, mono: bool) -> Self {
        Shared {
            playing: AtomicBool::new(true),
            drop_play: AtomicBool::new(false),
            varispeed: AtomicU64::new(varispeed.to_bits()),
            gain: AtomicU64::new(gain.to_bits()),
            gain_ramp: AtomicU64::new(0f64.to_bits()),
            mono: AtomicBool::new(mono),
            seek: AtomicU64::new(u64::MAX),
            settle: AtomicBool::new(false),
            wind: AtomicU64::new(0f64.to_bits()),
            lifted: AtomicBool::new(false),
            heads_up: AtomicBool::new(false),
            more_behind: AtomicBool::new(false),
            edge: AtomicI8::new(0),
            clock: Mutex::new(ClockSnap {
                pos: 0.0,
                at: Instant::now(),
                latency: 0.0,
                speed: 0.0,
                generation: 0,
            }),
            next: Mutex::new(None),
            prev: Mutex::new(None),
            went_back: AtomicBool::new(false),
            graveyard: Mutex::new(Vec::with_capacity(GRAVES)),
            drop: Mutex::new(None),
            current: Mutex::new((0, track)),
            grab: AtomicBool::new(false),
            hand: Mutex::new((0.0, 0.0, Instant::now(), 0)),
            stats: StreamStats::new(),
        }
    }
}

/// Play `track` through the deck, offline, at the file's own rate: the motor
/// brings it to set speed `speed` (negative: reverse) from position `from`
/// (frames), then `secs` seconds of exactly what the speakers would get are
/// recorded. Returns the recording and the track position where it starts.
/// For `--varispeed-test`.
pub fn record_deck(track: Arc<Track>, speed: f64, from: f64, secs: f64) -> (Track, f64) {
    let sr = track.sample_rate as f64;
    let shared = Shared::new(track.clone(), 1.0, 1.0, false);
    shared.seek.store(from.to_bits(), Ordering::Relaxed);
    let mut deck = Deck::new(track.clone(), &shared, sr, 2);
    let mut buf = vec![0.0f32; 1024];
    deck.render(&shared, &mut buf, Instant::now(), 0.0);
    shared.varispeed.store(speed.to_bits(), Ordering::Relaxed);
    // Let the motor settle (up to 2x in 0.3 s), then a buffer more.
    for _ in 0..((0.4 * sr) as usize / 512) {
        deck.render(&shared, &mut buf, Instant::now(), 0.0);
    }
    assert_eq!(deck.speed, speed, "the motor should hold the set speed");
    let start = deck.pos;
    let n = (secs * sr) as usize;
    let mut samples = Vec::with_capacity(2 * n + 1024);
    while samples.len() < 2 * n {
        deck.render(&shared, &mut buf, Instant::now(), 0.0);
        samples.extend_from_slice(&buf);
    }
    samples.truncate(2 * n);
    (Track { name: "recording".into(), sample_rate: track.sample_rate, samples, info: Default::default() }, start)
}

/// Audio buffer size requested from the device (frames): about 12 ms.
const BUFFER_FRAMES: u32 = 512;

/// Turntable feel: the motor changes the platter's speed by 1x over this
/// long (s), toward the set speed when playing or a stop when paused, like
/// a high-torque direct-drive deck: after the hand lets go, on play /
/// pause, and when the set speed or direction changes.
const SPIN_UP_S: f64 = 0.15;
/// The platter follows the hand through this much smoothing (s), so speed
/// changes at the screen's frame rate don't step audibly.
const HAND_SMOOTH_S: f64 = 0.008;
/// Under the hand, the record closes any gap to where the hand holds it
/// within about this long (s), on top of matching the hand's velocity.
const HAND_CATCH_S: f64 = 0.02;
/// The mono switch's crossfade (s): quick as a switch, slow enough not to
/// click.
const MONO_RAMP_S: f64 = 0.02;
/// The hand's position is extrapolated at most this far (s) past its last
/// reading.
const HAND_AHEAD_S: f64 = 0.05;
/// Fastest the hand can spin the record (times normal speed).
pub const MAX_SPEED: f64 = 8.0;
/// Winding (cue / review, a held arrow key): the tape on the heads, heard,
/// pulled up to this speed (the hand's limit, so the interpolator's cost
/// is what a scratch already takes).
pub const CUE_SPEED: f64 = 8.0;
/// Fast wind (shift held too): the tape lifted off the heads, silent, at
/// this speed.
pub const LIFTED_SPEED: f64 = 60.0;
/// The wind motor: two lags in series, each this long (s), so the tape
/// gathers speed (a slow start, then a climb, then it levels off) like a
/// reel being pulled up; longer for fast wind, as there's more to get going.
const CUE_LAG_S: f64 = 0.3;
const LIFTED_LAG_S: f64 = 0.5;
/// Dropping from fast wind to cue (shift let go, the arrow still held):
/// the tape brakes this hard (two lags, each this long, s) while the heads
/// stay lifted, and they come down once it's slowed to HEADS_DOWN_SPEED,
/// so they never read tape going faster than the cue can play.
const WIND_BRAKE_LAG_S: f64 = 0.1;
const HEADS_DOWN_SPEED: f64 = CUE_SPEED * 1.05;
/// Letting go of a cue: the motor brings the tape back to the set speed
/// this many times harder than its usual spin-up, so play resumes promptly.
const CUE_BRAKE: f64 = 4.0;
/// The heads lifting off (or landing back on) the tape: a fade this long
/// (s), so the cut is never a click.
const LIFT_S: f64 = 0.015;
/// Varispeed range: ±8%, as on a Technics pitch fader.
pub const VARISPEED_RANGE: f64 = 0.08;
/// Below this speed the output fades out: a record held still (or barely
/// moving) is silent, not a frozen sample value.
pub const QUIET_SPEED: f64 = 0.06;

pub struct Player {
    /// The track being heard (it changes over to a queued track only once
    /// that track's first sample reaches the speakers).
    pub track: Arc<Track>,
    /// True when the device refused the file's rate and we resample.
    pub resampled: bool,
    pub device_rate: u32,
    /// The output device as the audio library names it ("default" is
    /// ALSA's default: PipeWire's, where it runs), and the stream's
    /// channel count.
    pub device_name: String,
    pub channels: u16,
    /// The buffer asked for and granted (frames); None: the device
    /// wouldn't take it, and runs at its own default.
    pub buffer: Option<u32>,
    generation: u64,
    /// A needle drop sent (drop_on) and not yet taken up, and where the
    /// needle was in this track when it was sent: until the drop is taken
    /// up here (poll_advance), that's where the needle reads, as the
    /// engine's position by then belongs to the new track.
    dropping: bool,
    drop_from: f64,
    shared: Arc<Shared>,
    _stream: cpal::Stream,
}

/// A track's identity, for telling which one a position refers to.
fn track_id(t: &Arc<Track>) -> usize {
    Arc::as_ptr(t) as usize
}

/// What poll_advance saw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Advance {
    None,
    /// Into the queued track, gaplessly.
    Gapless,
    /// Back into the queued previous track (from its end), gaplessly.
    GaplessBack,
    /// Onto a needle drop's track.
    Dropped,
}

impl Player {
    /// `varispeed`: the set speed and direction to start at (see
    /// set_varispeed); `from`: where the needle goes down (frames).
    /// `playing`: whether the motor runs from the start (false: the needle
    /// goes down on a stopped record, as after a locate while paused).
    pub fn new(track: Arc<Track>, varispeed: f64, gain: f64, mono: bool, from: f64, playing: bool) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no audio output device")?;

        // Prefer the file's own rate (bit-exact playback). PipeWire/Pulse via ALSA
        // accept any rate; fall back to the device default plus resampling if not.
        let want = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(track.sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };
        let shared = Arc::new(Shared::new(track.clone(), varispeed, gain, mono));
        shared.playing.store(playing, Ordering::Relaxed);
        if from > 0.0 {
            // Taken up by the first callback, before a sample is played.
            shared.seek.store(from.clamp(0.0, track.frames() as f64).to_bits(), Ordering::Relaxed);
        }

        // Small buffers keep the record responsive under a hand (and the
        // displays close to what's heard); fall back to the device's own
        // buffer size if it won't take them.
        let small = |c: &cpal::StreamConfig| cpal::StreamConfig { buffer_size: cpal::BufferSize::Fixed(BUFFER_FRAMES), ..c.clone() };
        let open = |c: &cpal::StreamConfig| {
            build(&device, &small(c), track.clone(), shared.clone())
                .map(|s| (s, Some(BUFFER_FRAMES), c.channels))
                .or_else(|_| build(&device, c, track.clone(), shared.clone()).map(|s| (s, None, c.channels)))
        };
        let ((stream, buffer, channels), device_rate) = match open(&want) {
            Ok(s) => (s, track.sample_rate),
            Err(e) => {
                let def = device.default_output_config().map_err(|e| e.to_string())?;
                let cfg = cpal::StreamConfig {
                    channels: def.channels(),
                    sample_rate: def.sample_rate(),
                    buffer_size: cpal::BufferSize::Default,
                };
                eprintln!(
                    "note: device refused {} Hz ({e}); playing at {} Hz, resampled (windowed sinc)",
                    track.sample_rate, cfg.sample_rate.0
                );
                (open(&cfg)?, cfg.sample_rate.0)
            }
        };
        stream.play().map_err(|e| e.to_string())?;
        if device_rate != track.sample_rate {
            eprintln!("output: {device_rate} Hz (resampled)");
        }
        let resampled = device_rate != track.sample_rate;
        let device_name = device.name().unwrap_or_default();
        Ok(Self { track, resampled, device_rate, device_name, channels, buffer, generation: 0, dropping: false, drop_from: 0.0, shared, _stream: stream })
    }

    /// Continue into `next` without a gap when the current track ends. Only
    /// for a track at the same sample rate (the stream runs at one rate);
    /// returns false otherwise.
    pub fn queue_next(&self, next: Arc<Track>) -> bool {
        if next.sample_rate != self.track.sample_rate {
            return false;
        }
        *self.shared.next.lock().unwrap() = Some(next);
        true
    }

    /// Continue back into `prev` (from its end) without a gap when the
    /// record runs backwards past the current track's start, or clear it
    /// (None). Same sample rate only; returns whether it's queued.
    pub fn queue_prev(&self, prev: Option<Arc<Track>>) -> bool {
        let prev = prev.filter(|p| p.sample_rate == self.track.sample_rate);
        let queued = prev.is_some();
        *self.shared.prev.lock().unwrap() = prev;
        queued
    }

    /// Drop the needle on `track` at `from` (frames) without stopping the
    /// stream: the callback swaps the record at its next buffer, so there's
    /// no gap, only the cut. Only for a track at the stream's rate (returns
    /// false otherwise). Anything queued to follow is dropped: it followed
    /// the old track. poll_advance reports it (Advance::Dropped). `play`
    /// sets a stopped record turning as it goes down; false leaves play /
    /// pause as it is.
    pub fn drop_on(&mut self, track: Arc<Track>, from: f64, play: bool) -> bool {
        if track.sample_rate != self.track.sample_rate {
            return false;
        }
        // (Before the drop itself: the callback reads it on taking that.)
        self.shared.drop_play.store(play, Ordering::Relaxed);
        *self.shared.next.lock().unwrap() = None;
        *self.shared.prev.lock().unwrap() = None;
        self.drop_from = self.audible_pos();
        *self.shared.drop.lock().unwrap() = Some((track, from));
        self.dropping = true;
        true
    }

    /// Whether the callback has moved on to another track: the queued one
    /// (Gapless, once it's reaching the speakers) or a needle drop's
    /// (Dropped); `track` is then that track. Call once per frame.
    /// The tracks the callback has let go of, to be freed off the audio
    /// thread (and off the frame: see main's let_go). Empty mostly.
    pub fn sweep(&self) -> Vec<Arc<Track>> {
        let mut g = self.shared.graveyard.lock().unwrap();
        if g.is_empty() {
            return Vec::new();
        }
        std::mem::replace(&mut *g, Vec::with_capacity(GRAVES))
    }

    pub fn poll_advance(&mut self) -> Advance {
        let snap = *self.shared.clock.lock().unwrap();
        if snap.generation == self.generation {
            return Advance::None;
        }
        let (generation, track) = self.shared.current.lock().unwrap().clone();
        if generation == snap.generation && !self.dropping && track_id(&track) == track_id(&self.track) {
            // Over a splice and back again (a hand on the record, rocking
            // across it) since the last look: still this track.
            self.generation = generation;
            return Advance::None;
        }
        let heard = snap.pos + (self.elapsed(&snap) - snap.latency) * track.sample_rate as f64 * snap.speed;
        // (Until the new track's first sample, or last one going back,
        // reaches the speakers, it's still the old one's.)
        if generation != snap.generation || (!self.dropping && (heard < 0.0 || heard > track.frames() as f64)) {
            return Advance::None;
        }
        self.track = track;
        self.generation = generation;
        if std::mem::take(&mut self.dropping) {
            Advance::Dropped
        } else if self.shared.went_back.load(Ordering::Relaxed) {
            Advance::GaplessBack
        } else {
            Advance::Gapless
        }
    }


    /// True when the current track has played to its end with nothing queued.
    pub fn finished(&self) -> bool {
        !self.is_playing()
            && self.shared.clock.lock().unwrap().generation == self.generation
            && self.audible_pos() >= self.track.frames() as f64 - 1.0
    }

    /// What to add to a position the callback gives (frames of the track
    /// it's on) for this one's frames: 0 while it's on this track; across a
    /// splice the app hasn't caught up with yet, this track's length (the
    /// callback's gone on into the next) or less the track before's (gone
    /// back into it).
    fn engine_offset(&self, snap: &ClockSnap) -> f64 {
        if snap.generation == self.generation {
            return 0.0;
        }
        let (generation, track) = self.shared.current.lock().unwrap().clone();
        if generation != snap.generation || track_id(&track) == track_id(&self.track) {
            return 0.0;
        }
        if self.shared.went_back.load(Ordering::Relaxed) { -(track.frames() as f64) } else { self.track.frames() as f64 }
    }

    /// How far a hand can take the record, in this track's frames: on
    /// across a splice into a neighbour the callback has queued (or is on
    /// already), else to this track's ends.
    pub fn reach(&self) -> (f64, f64) {
        let len = |q: &Mutex<Option<Arc<Track>>>| q.lock().unwrap().as_ref().map(|t| (track_id(t), t.frames() as f64));
        let (_, cur) = self.shared.current.lock().unwrap().clone();
        let me = self.track.frames() as f64;
        let (before, after) = (len(&self.shared.prev), len(&self.shared.next));
        if track_id(&cur) == track_id(&self.track) {
            (-before.map_or(0.0, |b| b.1), me + after.map_or(0.0, |a| a.1))
        } else if before.is_some_and(|b| b.0 == track_id(&self.track)) {
            // The callback's gone on into the next track.
            (0.0, me + cur.frames() as f64)
        } else if after.is_some_and(|a| a.0 == track_id(&self.track)) {
            // ... or back into the one before.
            (-(cur.frames() as f64), me)
        } else {
            (0.0, me)
        }
    }

    /// The tracks spliced either side of this one, as the callback has
    /// them (queued, or on one already across a splice the app hasn't
    /// caught up with): what's heard on across a join.
    pub fn neighbours(&self) -> (Option<Arc<Track>>, Option<Arc<Track>>) {
        let (_, cur) = self.shared.current.lock().unwrap().clone();
        let before = self.shared.prev.lock().unwrap().clone();
        let after = self.shared.next.lock().unwrap().clone();
        let me = track_id(&self.track);
        if track_id(&cur) == me {
            (before, after)
        } else if before.as_ref().is_some_and(|t| track_id(t) == me) {
            (None, Some(cur))
        } else if after.as_ref().is_some_and(|t| track_id(t) == me) {
            (Some(cur), None)
        } else {
            (None, None)
        }
    }

    fn elapsed(&self, snap: &ClockSnap) -> f64 {
        Instant::now().duration_since(snap.at).as_secs_f64()
    }

    /// Put a hand on the record (true) or lift it (false). While it's on,
    /// the platter follows the hand; lifting it lets the motor bring the
    /// record from the hand's speed back to 1x (playing) or to a stop (paused).
    pub fn set_grab(&self, on: bool) {
        if on {
            self.set_hand(self.engine_pos(), 0.0);
        }
        self.shared.grab.store(on, Ordering::Relaxed);
    }

    /// Where the hand holds the record (track frames) and how fast it's
    /// moving it (frames/s; negative = backwards). The audio callback steers
    /// the platter after it sample by sample.
    pub fn set_hand(&self, pos: f64, vel: f64) {
        *self.shared.hand.lock().unwrap() = (pos, vel, Instant::now(), track_id(&self.track));
    }

    /// Where the callback is reading now (frames), without the output
    /// latency: the record's position under the needle as the engine sees it.
    pub fn engine_pos(&self) -> f64 {
        let snap = *self.shared.clock.lock().unwrap();
        if snap.generation != self.generation && self.dropping {
            return self.drop_from;
        }
        snap.pos + self.elapsed(&snap) * self.track.sample_rate as f64 * snap.speed + self.engine_offset(&snap)
    }

    /// The heads off the tape (fast wind; until they're back down).
    pub fn heads_up(&self) -> bool {
        self.shared.heads_up.load(Ordering::Relaxed)
    }

    /// Whether the speakers are getting silence: paused, stopped at the
    /// end, or the record held (or barely moving) under a hand. The output
    /// fades out below QUIET_SPEED, so that's the line.
    pub fn output_silent(&self) -> bool {
        self.shared.heads_up.load(Ordering::Relaxed) || self.shared.clock.lock().unwrap().speed.abs() < QUIET_SPEED
    }

    pub fn toggle_pause(&self) {
        self.shared.playing.fetch_xor(true, Ordering::Relaxed);
    }

    /// Set the speed the motor holds the platter at while playing: 1 is
    /// normal, negative plays in reverse. The motor ramps to it.
    /// Set the listening level: linear `gain` (1 = unity: the file's own
    /// samples, untouched), reached over `ramp` s, evenly in decibels (so
    /// the change is heard at one rate throughout, and no step is audible).
    pub fn set_gain(&self, gain: f64, ramp: f64) {
        self.shared.gain_ramp.store(ramp.to_bits(), Ordering::Relaxed);
        self.shared.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// The mode switch: stereo, or mono (both speakers (L + R) / 2).
    pub fn set_mono(&self, on: bool) {
        self.shared.mono.store(on, Ordering::Relaxed);
    }

    pub fn set_varispeed(&self, v: f64) {
        self.shared.varispeed.store(v.to_bits(), Ordering::Relaxed);
    }

    /// The platter's speed right now (1 = normal; negative = backwards):
    /// ramps, hands and pauses included.
    pub fn speed(&self) -> f64 {
        self.shared.clock.lock().unwrap().speed
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    /// Wind the tape (a held arrow key): pulled up to `speed` (signed, times
    /// normal; 0 stops winding, and the motor brings the tape back to the
    /// set speed, or a stop when paused), `lifted` off the heads (silent)
    /// or heard.
    pub fn set_wind(&self, speed: f64, lifted: bool) {
        self.shared.lifted.store(lifted, Ordering::Relaxed);
        self.shared.wind.store(speed.to_bits(), Ordering::Relaxed);
    }

    /// Whether there's a track before this one (see Shared::more_behind).
    pub fn set_more_behind(&self, more: bool) {
        self.shared.more_behind.store(more, Ordering::Relaxed);
    }

    /// Where winding has run up against the end of this track with nothing
    /// queued past it: -1 the start, +1 the end, 0 not (see set_wind).
    pub fn wind_edge(&self) -> i8 {
        self.shared.edge.load(Ordering::Relaxed)
    }

    /// Stop whatever the platter is coasting at (a throw) and put it on the
    /// motor's speed at once: the set speed playing, standing still paused.
    /// (A hand still on the record keeps it.)
    pub fn settle(&self) {
        self.shared.settle.store(true, Ordering::Relaxed);
    }

    pub fn seek_to(&self, frames: f64) {
        let f = frames.clamp(0.0, self.track.frames() as f64);
        self.shared.seek.store(f.to_bits(), Ordering::Relaxed);
    }

    /// Track position (in frames, fractional) of the sample being heard right now.
    /// The callback's own figures since the last reading (see StreamStats).
    pub fn stats(&self) -> StatsWindow {
        self.shared.stats.take()
    }

    pub fn audible_pos(&self) -> f64 {
        let snap = *self.shared.clock.lock().unwrap();
        let sr = self.track.sample_rate as f64;
        if snap.generation != self.generation && self.dropping {
            // The engine's on the dropped-on track already; this one's
            // needle is where it was lifted.
            return self.drop_from;
        }
        // (The callback may have moved on across a splice whose first
        // samples haven't reached the speakers yet: still the old tail, or
        // going back, the old head, before this track's start.)
        let p = snap.pos + (self.elapsed(&snap) - snap.latency) * sr * snap.speed + self.engine_offset(&snap);
        // (On past the track's ends into a neighbour the player has, so a
        // place read just as the record crosses a splice runs on through
        // it rather than standing at the join for a moment.)
        let (lo, hi) = self.reach();
        p.clamp(lo, hi)
    }
}

fn build(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    track: Arc<Track>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String> {
    let mut deck = Deck::new(track, &shared, cfg.sample_rate.0 as f64, cfg.channels as usize);
    let (ch, rate) = (cfg.channels.max(1) as usize, cfg.sample_rate.0 as f64);
    // DIRGE_MUTE=1: output silence but keep the clock running (for testing).
    deck.mute = std::env::var_os("DIRGE_MUTE").is_some_and(|v| v != "0");
    device
        .build_output_stream(
            cfg,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let t0 = Instant::now();
                let ts = info.timestamp();
                let latency = ts.playback.duration_since(&ts.callback).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                deck.render(&shared, data, t0, latency);
                shared.stats.record(data.len() / ch, rate, latency, t0.elapsed());
            },
            |e| eprintln!("audio stream error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// The turntable itself: the record, the platter and the motor, as run by
/// the audio callback (and by tests, without a sound card).
struct Deck {
    track: Arc<Track>,
    total: f64,
    /// Track position (frames, fractional) of the next output frame.
    pos: f64,
    generation: u64,
    /// Platter speed, and whether the motor is bringing it to speed (or to
    /// a stop) after a hand let go, play / pause, or a new set speed.
    speed: f64,
    spinning_up: bool,
    /// Winding: the wind motor's two stages (its drive, and the tape's
    /// speed following it), whether it's running, whether the tape is at
    /// an edge of its track (-1 / +1; silent there, the motor's speed kept
    /// for the next track), and the motor easing back from a cue (harder
    /// than a spin-up).
    wind_a: f64,
    wind_v: f64,
    winding: bool,
    edge: i8,
    braking: bool,
    /// The heads on the tape (1) or lifted off it (0), and in between
    /// while they move (see LIFT_S).
    heads: f64,
    was_grabbed: bool,
    was_playing: bool,
    was_vs: f64,
    /// File frames to advance per device frame at normal speed. When rates
    /// match this is 1.0, the position stays an integer, and samples pass
    /// through untouched.
    step: f64,
    dev_sr: f64,
    channels: usize,
    hand_k: f64,
    torque: f64,
    /// Otherwise (resampling, or the record at another speed): band-limited
    /// interpolation with its cutoff at exactly the output's Nyquist
    /// frequency for the speed of the moment (see resample.rs).
    interp: &'static crate::resample::Interpolator,
    mute: bool,
    /// The listening level now (linear), the level it's heading for, and
    /// its step per output frame. The one gain stage, after everything
    /// else; at exactly 1 it isn't applied at all (bit-exact).
    gain: f64,
    gain_target: f64,
    gain_step: f64,
    /// The mode switch, last of all: how far toward mono (0 stereo, 1 mono),
    /// moving over MONO_RAMP_S so the switch never clicks. At 0 the stage
    /// steps aside (bit-exact).
    mono: f64,
    /// The tracks spliced before and after this one, as queued (taken up
    /// at each buffer): across a join, the interpolator reads on into
    /// them, and the hand's place may be in one of them.
    before: Option<Arc<Track>>,
    after: Option<Arc<Track>>,
    /// Tracks let go of while the graveyard was busy, to hand over next
    /// time (see retire).
    held: Vec<Arc<Track>>,
}

/// Room kept in the graveyard (and the deck's own hold), so handing a
/// track over never allocates in the callback.
const GRAVES: usize = 16;

impl Deck {
    fn new(track: Arc<Track>, shared: &Shared, dev_sr: f64, channels: usize) -> Self {
        let vs = f64::from_bits(shared.varispeed.load(Ordering::Relaxed));
        let playing = shared.playing.load(Ordering::Relaxed);
        Self {
            total: track.frames() as f64,
            step: track.sample_rate as f64 / dev_sr,
            track,
            pos: 0.0,
            generation: 0,
            // Paused from the start: the platter is standing still.
            speed: if playing { vs } else { 0.0 },
            spinning_up: false,
            wind_a: 0.0,
            wind_v: 0.0,
            winding: false,
            edge: 0,
            braking: false,
            heads: 1.0,
            was_grabbed: false,
            was_playing: shared.playing.load(Ordering::Relaxed),
            was_vs: vs,
            dev_sr,
            channels,
            hand_k: 1.0 - (-1.0 / (HAND_SMOOTH_S * dev_sr)).exp(),
            torque: 1.0 / (SPIN_UP_S * dev_sr),
            interp: crate::resample::shared(),
            mute: false,
            gain: f64::from_bits(shared.gain.load(Ordering::Relaxed)),
            gain_target: f64::from_bits(shared.gain.load(Ordering::Relaxed)),
            gain_step: 1.0,
            mono: if shared.mono.load(Ordering::Relaxed) { 1.0 } else { 0.0 },
            before: None,
            after: None,
            held: Vec::with_capacity(GRAVES),
        }
    }

    /// A track the callback lets go of: never freed here (a decoded track
    /// is hundreds of MB, tens of ms to free: the buffer would run dry),
    /// but handed to the app to free off this thread, or held a moment if
    /// it's busy taking the last ones.
    fn retire(&mut self, shared: &Shared, t: Option<Arc<Track>>) {
        if let Some(t) = t {
            self.held.push(t);
        }
        if self.held.is_empty() {
            return;
        }
        if let Ok(mut g) = shared.graveyard.try_lock() {
            g.extend(self.held.drain(..));
        }
    }

    /// Where the hand's frames are, in this track's: 0 for this track, less
    /// the one before's length if they're the one before's, plus this
    /// one's if they're the one after's (None: none of these).
    fn hand_offset(&self, id: usize) -> Option<f64> {
        if id == track_id(&self.track) {
            Some(0.0)
        } else if let Some(t) = self.before.as_ref().filter(|t| track_id(t) == id) {
            Some(-(t.frames() as f64))
        } else if self.after.as_ref().is_some_and(|t| track_id(t) == id) {
            Some(self.total)
        } else {
            None
        }
    }

    /// Past this track's end (or, `back`, before its start): carry straight
    /// on into the track queued that way, the position running on across
    /// the join, sample for sample. The track left becomes the one queued
    /// the other way (it's the neighbour on that side now), so the record
    /// can go straight back across. Returns how far positions moved (add
    /// it to a position in the old track's frames for the new one's), or
    /// None if nothing's queued.
    fn carry(&mut self, shared: &Shared, back: bool) -> Option<f64> {
        let (this, other) = if back { (&shared.prev, &shared.next) } else { (&shared.next, &shared.prev) };
        let t = this.try_lock().ok().and_then(|mut q| q.take())?;
        let moved = if back { t.frames() as f64 } else { -self.total };
        self.pos += moved;
        let left = std::mem::replace(&mut self.track, t);
        self.total = self.track.frames() as f64;
        self.generation += 1;
        let gone = other.lock().unwrap().replace(left.clone());
        self.retire(shared, gone);
        let (before, after) = if back { (None, Some(left)) } else { (Some(left), None) };
        let gone = std::mem::replace(&mut self.before, before);
        self.retire(shared, gone);
        let gone = std::mem::replace(&mut self.after, after);
        self.retire(shared, gone);
        shared.went_back.store(back, Ordering::Relaxed);
        let gone = std::mem::replace(&mut *shared.current.lock().unwrap(), (self.generation, self.track.clone())).1;
        self.retire(shared, Some(gone));
        Some(moved)
    }

    /// Fill one output buffer (interleaved, `channels` per frame). `now` is
    /// when the callback ran, `latency` how long until its first frame is
    /// heard.
    fn render(&mut self, shared: &Shared, data: &mut [f32], now: Instant, latency: f64) {
        let seek = shared.seek.swap(u64::MAX, Ordering::Relaxed);
        if seek != u64::MAX {
            self.pos = f64::from_bits(seek);
            self.edge = 0;
        }
        // A needle drop onto another track: the platter keeps turning (the
        // speed and the motor carry on), the record under it changes.
        if let Some((t, from)) = shared.drop.try_lock().ok().and_then(|mut d| d.take()) {
            let gone = std::mem::replace(&mut self.track, t);
            self.retire(shared, Some(gone));
            self.total = self.track.frames() as f64;
            self.pos = from.clamp(0.0, self.total);
            self.generation += 1;
            let gone = std::mem::replace(&mut *shared.current.lock().unwrap(), (self.generation, self.track.clone())).1;
            self.retire(shared, Some(gone));
            self.edge = 0;
            // (Taken with the drop, so a record that had run out isn't
            // stopped again at the old track's end.)
            if shared.drop_play.swap(false, Ordering::Relaxed) {
                shared.playing.store(true, Ordering::Relaxed);
            }
        }
        // The neighbours as queued now (kept if the queue's busy).
        let mut gone = [None, None];
        for (k, (slot, q)) in [(&mut self.before, &shared.prev), (&mut self.after, &shared.next)].into_iter().enumerate() {
            if let Ok(q) = q.try_lock() {
                if q.as_ref().map(track_id) != slot.as_ref().map(track_id) {
                    gone[k] = std::mem::replace(slot, q.clone());
                }
            }
        }
        for g in gone {
            self.retire(shared, g);
        }
        // (Any held from a busy moment.)
        self.retire(shared, None);
        let grab = shared.grab.load(Ordering::Relaxed);
        let (hand_pos, hand_vel, hand_at, hand_id) = *shared.hand.lock().unwrap();
        // The hand's place in this track's frames (it may be given in a
        // neighbour's: the app catches up with a crossing a frame later).
        // Not one of these tracks: hold the record where it is.
        let mut hand_off = self.hand_offset(hand_id);
        let file_sr = self.track.sample_rate as f64;
        let playing = shared.playing.load(Ordering::Relaxed);
        let vs = f64::from_bits(shared.varispeed.load(Ordering::Relaxed));
        // The motor runs until the record reaches the end it's heading for.
        let motor = playing && if vs >= 0.0 { self.pos < self.total } else { self.pos > 0.0 };
        // Letting go hands the platter, at whatever speed the hand left it,
        // to the motor: it pulls it to the set speed when playing and to a
        // stop when paused, at the same torque either way, so a throw
        // carries the same weight whether or not it's playing. Play / pause
        // is the same motor starting or stopping, and a new set speed the
        // motor finding it.
        if (self.was_grabbed && !grab) || playing != self.was_playing || vs != self.was_vs {
            self.spinning_up = true;
        }
        self.was_grabbed = grab;
        self.was_playing = playing;
        self.was_vs = vs;
        let goal = if motor { vs } else { 0.0 };
        if shared.settle.swap(false, Ordering::Relaxed) && !grab {
            self.spinning_up = false;
        }
        // Winding: the wind motor takes the tape from wherever it is (the
        // platter's speed now); letting go hands it back to the motor, from
        // a cue at the wind speed (eased back harder than a spin-up), from
        // a fast wind at once as the heads come down (nothing to hear in
        // between).
        let wind = f64::from_bits(shared.wind.load(Ordering::Relaxed));
        let lifted = wind != 0.0 && shared.lifted.load(Ordering::Relaxed);
        if wind != 0.0 && !self.winding && !grab {
            self.winding = true;
            self.wind_a = self.speed;
            self.wind_v = self.speed;
            self.braking = false;
        } else if (wind == 0.0 || grab) && self.winding {
            self.winding = false;
            self.edge = 0;
            if self.heads < 1.0 {
                self.speed = goal;
                self.spinning_up = false;
                if goal.abs() == 1.0 && self.step == 1.0 {
                    self.pos = self.pos.round();
                }
            } else {
                self.spinning_up = true;
                self.braking = true;
            }
        }
        // Fast wind to cue: braking (the heads stay up until it's slow).
        let fast = self.winding && self.wind_v.abs() > HEADS_DOWN_SPEED;
        let braking = fast && !lifted && wind.abs() < self.wind_v.abs();
        let lag = if braking { WIND_BRAKE_LAG_S } else if lifted { LIFTED_LAG_S } else { CUE_LAG_S };
        let wind_k = 1.0 - (-1.0 / (lag * self.dev_sr)).exp();
        let heads_to = if lifted || fast { 0.0 } else { 1.0 };
        let heads_step = 1.0 / (LIFT_S * self.dev_sr);
        if !grab && !self.spinning_up && !self.winding {
            self.speed = goal;
        }
        if self.winding && self.edge != 0 {
            self.speed = 0.0;
        }
        if let Ok(mut c) = shared.clock.try_lock() {
            *c = ClockSnap { pos: self.pos, at: now, latency, speed: self.speed, generation: self.generation };
        }
        let ahead0 = now.saturating_duration_since(hand_at).as_secs_f64();
        let (step, torque) = (self.step, self.torque);
        // A new listening level: a ramp to it over the time asked, even in
        // decibels, as the ear hears it (a straight line in amplitude puts
        // most of a big cut's drop at the end, where it reads as a cut); a
        // whole frame's worth at least, so even "now" doesn't click.
        let mono_target = if shared.mono.load(Ordering::Relaxed) { 1.0 } else { 0.0 };
        let target = f64::from_bits(shared.gain.load(Ordering::Relaxed));
        if target != self.gain_target {
            let ramp = f64::from_bits(shared.gain_ramp.load(Ordering::Relaxed)).max(0.005);
            self.gain_target = target;
            // (The factor each sample is multiplied by; gains are never 0.)
            let (from, to) = (self.gain.max(1e-9), target.max(1e-9));
            self.gain_step = (to / from).powf(1.0 / (ramp * self.dev_sr));
        }

        for (n, frame) in data.chunks_exact_mut(self.channels).enumerate() {
            if grab {
                // Where the hand is now (extrapolated a little past its last
                // reading), and the speed that keeps up with it.
                let ahead = (ahead0 + n as f64 / self.dev_sr).min(HAND_AHEAD_S);
                let want = match hand_off {
                    Some(off) => (hand_vel + (hand_pos + off + hand_vel * ahead - self.pos) / HAND_CATCH_S) / file_sr,
                    None => 0.0,
                };
                self.speed += (want.clamp(-MAX_SPEED, MAX_SPEED) - self.speed) * self.hand_k;
            } else if self.winding {
                self.wind_a += (wind - self.wind_a) * wind_k;
                self.wind_v += (self.wind_a - self.wind_v) * wind_k;
                // Run up against the track's edge: silent there until the
                // next track's put on (or the wind turns back).
                if self.edge != 0 && (self.wind_v > 0.0) != (self.edge > 0) {
                    self.edge = 0;
                }
                self.speed = if self.edge != 0 { 0.0 } else { self.wind_v };
            } else if self.spinning_up {
                let torque = if self.braking { torque * CUE_BRAKE } else { torque };
                if (goal - self.speed).abs() <= torque {
                    self.speed = goal;
                    self.spinning_up = false;
                    self.braking = false;
                    if self.speed.abs() == 1.0 && step == 1.0 {
                        // Back on the sample grid: bit-exact again (forwards
                        // or backwards).
                        self.pos = self.pos.round();
                    }
                } else {
                    self.speed += torque.copysign(goal - self.speed);
                }
            }
            if self.heads != heads_to {
                let d = heads_to - self.heads;
                self.heads = if d.abs() <= heads_step { heads_to } else { self.heads + heads_step.copysign(d) };
            }
            let speed = self.speed;
            let (l, r) = if speed != 0.0 {
                let pos = self.pos;
                let i = pos.floor();
                let s = if self.heads == 0.0 {
                    // Lifted off the heads: nothing to read.
                    (0.0, 0.0)
                } else if pos == i && step == 1.0 && speed.abs() == 1.0 {
                    self.track.frame(i as i64)
                } else {
                    // (Past the hand's limit only while the heads lift off
                    // a fast wind: the filter held there, fading out.)
                    self.interp.at_seam(&self.track, self.before.as_deref(), self.after.as_deref(), pos, step * speed.clamp(-MAX_SPEED, MAX_SPEED))
                };
                let g = ((speed.abs() / QUIET_SPEED).min(1.0) * self.heads) as f32;
                self.pos += step * speed;
                if self.winding {
                    // On into the queued track either way at speed,
                    // gaplessly; with nothing queued, the track's edge.
                    if self.pos < 0.0 {
                        if self.carry(shared, true).is_none() {
                            self.pos = 0.0;
                            self.edge = -1;
                            self.speed = 0.0;
                        }
                    } else if self.pos >= self.total {
                        if self.carry(shared, false).is_none() {
                            self.pos = self.total;
                            self.edge = 1;
                            self.speed = 0.0;
                        }
                    }
                } else if grab || self.spinning_up {
                    // Under the hand (or coasting from a throw, or while the
                    // motor ramps): across a splice into the neighbour, as
                    // the tape runs, the hand's place moving with it; with
                    // none there, held at the end (the motor stops it).
                    let across = if self.pos < 0.0 {
                        self.carry(shared, true)
                    } else if self.pos >= self.total {
                        self.carry(shared, false)
                    } else {
                        None
                    };
                    if let (Some(moved), Some(off)) = (across, hand_off.as_mut()) {
                        *off += moved;
                    }
                    // (Up to the last frame, where nothing follows; with a
                    // track after, on up to the join itself, slowly or not:
                    // the interpolator reads across it.)
                    let top = if self.after.is_some() { self.total } else { (self.total - 1.0).max(0.0) };
                    let held = self.pos.clamp(0.0, top);
                    if held != self.pos && !grab {
                        self.speed = 0.0;
                        self.spinning_up = false;
                        if self.pos < 0.0 && goal < 0.0 && shared.more_behind.load(Ordering::Relaxed) {
                            self.edge = -1;
                        }
                    }
                    self.pos = held;
                } else if self.pos < 0.0 {
                    // Reverse: back into the queued previous track,
                    // gaplessly. Otherwise the record stops at the start;
                    // with a track before it, it waits there for that one
                    // (the edge).
                    if self.carry(shared, true).is_none() {
                        self.pos = 0.0;
                        self.speed = 0.0;
                        if shared.more_behind.load(Ordering::Relaxed) {
                            self.edge = -1;
                        }
                    }
                } else if self.pos >= self.total {
                    // Gapless: carry straight on into the queued track.
                    if self.carry(shared, false).is_none() {
                        self.speed = 0.0;
                    }
                }
                (s.0 * g, s.1 * g)
            } else {
                (0.0, 0.0)
            };
            // The listening level, ramped to its target (see set_gain).
            if self.gain != self.gain_target {
                let next = self.gain * self.gain_step;
                let past = if self.gain_step > 1.0 { next >= self.gain_target } else { next <= self.gain_target };
                self.gain = if past { self.gain_target } else { next };
            }
            let (l, r) = if self.gain == 1.0 { (l, r) } else { ((l as f64 * self.gain) as f32, (r as f64 * self.gain) as f32) };
            // Mono: the two channels' average (centered sound keeps its
            // level, the sum never clips), faded in or out over MONO_RAMP_S.
            if self.mono != mono_target {
                let step = 1.0 / (MONO_RAMP_S * self.dev_sr);
                self.mono = if (mono_target - self.mono).abs() <= step { mono_target } else { self.mono + step.copysign(mono_target - self.mono) };
            }
            let (l, r) = if self.mono == 0.0 {
                (l, r)
            } else {
                let m = 0.5 * (l + r);
                let k = self.mono as f32;
                (l + k * (m - l), r + k * (m - r))
            };
            let (l, r) = if self.mute { (0.0, 0.0) } else { (l, r) };
            frame[0] = l;
            if self.channels > 1 {
                frame[1] = r;
            }
            for x in frame.iter_mut().skip(2) {
                *x = 0.0;
            }
        }
        // (A wait at a start for the track before ends if the record's
        // turned forwards, held or stopped.)
        if !self.winding && self.edge != 0 && (vs >= 0.0 || grab || !playing) {
            self.edge = 0;
        }
        shared.edge.store(self.edge, Ordering::Relaxed);
        shared.heads_up.store(self.heads < 0.5, Ordering::Relaxed);
        // (Winding leaves play / pause as it was: it's the wind motor at an
        // end, not the record played out; nor does the wait at a start for
        // the track before.)
        if !self.winding && self.edge == 0 && (self.pos >= self.total || (vs < 0.0 && self.pos <= 0.0 && !grab)) {
            shared.playing.store(false, Ordering::Relaxed);
        }
    }
}

/// What the sound hardware is doing right now, from the kernel's ALSA state
/// (/proc/asound): the rate and sample format of each running playback
/// stream. This is what actually reaches the DAC, after the sound server.
#[derive(Clone, Debug, PartialEq)]
pub struct HwStream {
    pub card: String,
    pub rate: u32,
    pub format: String,
}

pub fn running_hw_streams() -> Vec<HwStream> {
    let mut out = Vec::new();
    let Ok(cards) = std::fs::read_dir("/proc/asound") else { return out };
    for card in cards.flatten() {
        let name = card.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") {
            continue;
        }
        let id = std::fs::read_to_string(card.path().join("id")).unwrap_or_default().trim().to_string();
        let Ok(pcms) = std::fs::read_dir(card.path()) else { continue };
        for pcm in pcms.flatten() {
            let pn = pcm.file_name().to_string_lossy().into_owned();
            if !(pn.starts_with("pcm") && pn.ends_with('p')) {
                continue;
            }
            let Ok(subs) = std::fs::read_dir(pcm.path()) else { continue };
            for sub in subs.flatten() {
                let status = std::fs::read_to_string(sub.path().join("status")).unwrap_or_default();
                if !status.contains("RUNNING") {
                    continue;
                }
                let params = std::fs::read_to_string(sub.path().join("hw_params")).unwrap_or_default();
                let field = |k: &str| {
                    params.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
                };
                let rate = field("rate:").and_then(|v| v.split_whitespace().next()?.parse().ok());
                if let Some(rate) = rate {
                    out.push(HwStream { card: id.clone(), rate, format: field("format:").unwrap_or_default() });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod year_tests {
    use super::tag_year;

    #[test]
    fn years_from_date_tags() {
        assert_eq!(tag_year("2024"), Some(2024));
        assert_eq!(tag_year("1987-03-01"), Some(1987));
        assert_eq!(tag_year(" 2001-09 "), Some(2001));
        assert_eq!(tag_year("87"), None);
        assert_eq!(tag_year("March 1987"), None);
        assert_eq!(tag_year("0000"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::natural_cmp;

    use super::*;
    use std::f64::consts::TAU;

    const SR: f64 = 44100.0;

    fn track(f: impl Fn(usize) -> f32, secs: f64) -> Arc<Track> {
        let n = (secs * SR) as usize;
        let samples = (0..n).flat_map(|i| { let v = f(i); [v, -v] }).collect();
        Arc::new(Track { name: "t".into(), sample_rate: SR as u32, samples, info: Default::default() })
    }

    fn noise(i: usize) -> f32 {
        // Deterministic white-ish noise.
        let x = (i as u64).wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.9
    }

    /// Run the deck for `frames` output frames (in 512-frame buffers) and
    /// return the left channel, with the platter speed after each buffer.
    fn run(deck: &mut Deck, shared: &Shared, frames: usize) -> (Vec<f32>, Vec<f64>) {
        let (mut out, mut speeds) = (Vec::new(), Vec::new());
        let mut buf = vec![0.0f32; 1024];
        while out.len() < frames {
            deck.render(shared, &mut buf, Instant::now(), 0.0);
            out.extend(buf.chunks(2).map(|f| f[0]));
            speeds.push(deck.speed);
        }
        out.truncate(frames);
        (out, speeds)
    }

    fn deck(t: &Arc<Track>, vs: f64) -> (Deck, Shared) {
        let shared = Shared::new(t.clone(), vs, 1.0, false);
        (Deck::new(t.clone(), &shared, SR, 2), shared)
    }

    /// A needle drop onto another track in the running stream: the very
    /// next buffer is the new track from exactly the frame asked (bit-exact
    /// at 1x), with no gap; and whatever was queued to follow the old track
    /// doesn't follow the new one.
    #[test]
    fn needle_drop_in_stream() {
        let a = track(|i| (i % 97) as f32 / 97.0, 2.0);
        let b = track(|i| -((i % 89) as f32) / 89.0 - 0.001, 3.0);
        let (mut d, sh) = deck(&a, 1.0);
        run(&mut d, &sh, 4096);
        *sh.next.lock().unwrap() = Some(a.clone());
        *sh.drop.lock().unwrap() = Some((b.clone(), 30000.0));
        *sh.next.lock().unwrap() = None; // (as Player::drop_on does)
        let (out, _) = run(&mut d, &sh, 2048);
        for (k, v) in out.iter().enumerate() {
            assert_eq!(*v, b.frame(30000 + k as i64).0, "frame {k}");
        }
        assert_eq!(sh.current.lock().unwrap().0, 1);
        // On to the end of b: it stops there (nothing queued after it).
        let (out, _) = run(&mut d, &sh, (3.0 * SR) as usize);
        assert_eq!(*out.last().unwrap(), 0.0);
        assert_eq!(sh.current.lock().unwrap().0, 1);
    }

    /// A locate (seek and settle) mid-throw: the coast stops there and the
    /// record plays on from the place at the set speed (or stands still,
    /// paused), at the next buffer.
    #[test]
    fn settle_cancels_a_throw() {
        let a = track(|i| (i % 97) as f32 / 97.0, 2.0);
        let (mut d, sh) = deck(&a, 1.0);
        run(&mut d, &sh, 4096);
        // Thrown: coasting fast, the motor still pulling it back.
        d.speed = 3.0;
        d.spinning_up = true;
        sh.seek.store(20000f64.to_bits(), Ordering::Relaxed);
        sh.settle.store(true, Ordering::Relaxed);
        let (out, speeds) = run(&mut d, &sh, 2048);
        assert!(speeds.iter().all(|&v| v == 1.0));
        for (k, v) in out.iter().enumerate() {
            assert_eq!(*v, a.frame(20000 + k as i64).0, "frame {k}");
        }
        // Paused, thrown backwards: it stands at the place.
        sh.playing.store(false, Ordering::Relaxed);
        run(&mut d, &sh, 2048);
        d.speed = -2.0;
        d.spinning_up = true;
        sh.seek.store(30000f64.to_bits(), Ordering::Relaxed);
        sh.settle.store(true, Ordering::Relaxed);
        let (_, speeds) = run(&mut d, &sh, 2048);
        assert!(speeds.iter().all(|&v| v == 0.0));
        assert_eq!(d.pos, 30000.0);
    }

    /// Cue: the wind motor gathers the tape up to CUE_SPEED in an S (slow
    /// off the mark, then climbing, then levelling off), heard all the way;
    /// letting go brings it back to the set speed promptly.
    #[test]
    fn cue_climbs_and_lets_go() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 60.0);
        let (mut d, sh) = deck(&a, 1.0);
        run(&mut d, &sh, 4096);
        sh.wind.store(CUE_SPEED.to_bits(), Ordering::Relaxed);
        let (out, speeds) = run(&mut d, &sh, (2.5 * SR) as usize);
        // Never faster than the cue, always climbing, and an S: the
        // steepest climb comes after the start.
        assert!(speeds.windows(2).all(|w| w[1] >= w[0] && w[1] <= CUE_SPEED));
        let steps: Vec<f64> = speeds.windows(2).map(|w| w[1] - w[0]).collect();
        let steepest = steps.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).unwrap().0;
        assert!(steepest > 2, "climb should gather pace (steepest at buffer {steepest})");
        assert!(*speeds.last().unwrap() > 7.0, "near cue speed after 2.5 s: {}", speeds.last().unwrap());
        assert!(out.iter().skip(out.len() / 2).any(|&v| v.abs() > 0.1), "heard while cueing");
        // Let go: back to 1x within a third of a second.
        sh.wind.store(0f64.to_bits(), Ordering::Relaxed);
        let (_, speeds) = run(&mut d, &sh, (0.35 * SR) as usize);
        assert_eq!(*speeds.last().unwrap(), 1.0);
        assert!(sh.playing.load(Ordering::Relaxed));
    }

    /// Fast wind: the heads lift (silent, no interpolation), the tape goes
    /// far past the hand's limit, and letting go puts it straight back on
    /// the set speed, bit-exact again.
    #[test]
    fn fast_wind_is_lifted() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 600.0);
        let (mut d, sh) = deck(&a, 1.0);
        run(&mut d, &sh, 4096);
        sh.lifted.store(true, Ordering::Relaxed);
        sh.wind.store(LIFTED_SPEED.to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, (0.1 * SR) as usize); // the heads lifting
        let (out, speeds) = run(&mut d, &sh, (2.0 * SR) as usize);
        assert!(out.iter().all(|&v| v == 0.0), "lifted: silent");
        assert!(*speeds.last().unwrap() > 30.0, "fast: {}", speeds.last().unwrap());
        sh.wind.store(0f64.to_bits(), Ordering::Relaxed);
        sh.lifted.store(false, Ordering::Relaxed);
        let at = d.pos;
        let (out, speeds) = run(&mut d, &sh, 4096);
        assert!(speeds.iter().all(|&v| v == 1.0));
        assert_eq!(d.pos.fract(), 0.0);
        // The heads come down over LIFT_S, then it's the file itself.
        let settled = (LIFT_S * SR) as usize + 2;
        for (k, v) in out.iter().enumerate().skip(settled) {
            assert_eq!(*v, a.frame(at.round() as i64 + k as i64).0, "frame {k}");
        }
    }

    /// Fast wind, then shift let go with the arrow still held: the tape
    /// brakes with the heads still up (silent, and never read faster than
    /// the cue can play), then they come down onto a cue at CUE_SPEED.
    #[test]
    fn fast_wind_drops_to_cue_cleanly() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 900.0);
        let (mut d, sh) = deck(&a, 1.0);
        sh.lifted.store(true, Ordering::Relaxed);
        sh.wind.store(LIFTED_SPEED.to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, (2.5 * SR) as usize);
        assert!(d.speed > 40.0);
        sh.lifted.store(false, Ordering::Relaxed);
        sh.wind.store(CUE_SPEED.to_bits(), Ordering::Relaxed);
        // Buffer by buffer: silent while faster than the heads can read;
        // braking all the way; down to cue speed within a second.
        let mut buf = vec![0.0f32; 1024];
        let mut last = d.speed;
        let mut heard_at = None;
        for n in 0..((1.5 * SR) as usize / 512) {
            let fast = d.speed > HEADS_DOWN_SPEED;
            d.render(&sh, &mut buf, Instant::now(), 0.0);
            assert!(d.speed <= last + 1e-9, "braking, not climbing");
            last = d.speed;
            if fast {
                assert!(buf.iter().all(|&v| v == 0.0), "heads up above cue speed (buffer {n})");
                assert!(sh.heads_up.load(Ordering::Relaxed));
            } else if heard_at.is_none() && buf.iter().any(|&v| v != 0.0) {
                heard_at = Some(n as f64 * 512.0 / SR);
            }
        }
        let t = heard_at.expect("the heads came down");
        assert!(t < 1.0, "back on the heads within a second: {t:.2} s");
        assert!((d.speed - CUE_SPEED).abs() < 0.5, "at cue speed: {}", d.speed);
        assert!(!sh.heads_up.load(Ordering::Relaxed));
    }

    /// Winding into the end of a track: on into the queued one at speed;
    /// with nothing queued, it stands silent at the edge, says so, and
    /// keeps its speed for the next track put on (play / pause untouched).
    #[test]
    fn wind_at_a_tracks_edges() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 1.0);
        let b = track(|i| ((i % 89) as f32 / 89.0) - 0.4, 3.0);
        let (mut d, sh) = deck(&a, 1.0);
        *sh.next.lock().unwrap() = Some(b.clone());
        sh.wind.store(CUE_SPEED.to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, (0.6 * SR) as usize);
        assert_eq!(sh.current.lock().unwrap().0, 1, "on into the queued track");
        // On to b's end, nothing queued: it stops there, silent.
        let (out, _) = run(&mut d, &sh, (1.5 * SR) as usize);
        assert_eq!(sh.edge.load(Ordering::Relaxed), 1);
        assert!(out.iter().rev().take(2048).all(|&v| v == 0.0));
        assert!(sh.playing.load(Ordering::Relaxed));
        let kept = d.wind_v;
        assert!(kept > 4.0);
        // The next track goes on under it: off again, at speed.
        *sh.drop.lock().unwrap() = Some((a.clone(), 0.0));
        let (_, speeds) = run(&mut d, &sh, 1024);
        assert_eq!(sh.edge.load(Ordering::Relaxed), 0);
        assert!(speeds[0] >= kept);
        // Backwards: stands at the start.
        sh.wind.store((-CUE_SPEED).to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, (2.0 * SR) as usize);
        assert_eq!(sh.edge.load(Ordering::Relaxed), -1);
        assert_eq!(d.pos, 0.0);
    }

    /// Played backwards into a track's start: with a track before it, the
    /// record waits there (silent, still playing) for that one, and runs on
    /// backwards from its end; at the tape's head it stops as before.
    #[test]
    fn reverse_runs_on_into_the_track_before() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 0.5);
        let b = track(|i| ((i % 89) as f32 / 89.0) - 0.4, 1.0);
        let (mut d, sh) = deck(&b, -1.0);
        sh.more_behind.store(true, Ordering::Relaxed);
        sh.seek.store(4000f64.to_bits(), Ordering::Relaxed);
        let (out, _) = run(&mut d, &sh, 8192);
        assert_eq!(sh.edge.load(Ordering::Relaxed), -1);
        assert!(sh.playing.load(Ordering::Relaxed));
        assert!(out.iter().rev().take(1024).all(|&v| v == 0.0));
        // The track before goes on at its end: backwards from there at once.
        *sh.drop.lock().unwrap() = Some((a.clone(), f64::INFINITY));
        let (_, speeds) = run(&mut d, &sh, 2048);
        assert!(speeds.iter().all(|&v| v == -1.0));
        assert_eq!(sh.edge.load(Ordering::Relaxed), 0);
        // The tape's head: it stops, as before.
        sh.more_behind.store(false, Ordering::Relaxed);
        run(&mut d, &sh, (0.6 * SR) as usize);
        assert_eq!(sh.edge.load(Ordering::Relaxed), 0);
        assert!(!sh.playing.load(Ordering::Relaxed));
    }

    /// Backwards past a track's start with the track before queued: the
    /// record runs on into its end sample for sample, no gap, no edge; the
    /// track that was queued ahead is let go (it followed the old one): the
    /// track left is queued ahead instead.
    #[test]
    fn reverse_runs_back_gaplessly() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 0.5);
        let b = track(|i| ((i % 89) as f32 / 89.0) - 0.4, 1.0);
        let c = track(|i| ((i % 73) as f32 / 73.0) - 0.3, 1.0);
        let (mut d, sh) = deck(&b, -1.0);
        sh.more_behind.store(true, Ordering::Relaxed);
        sh.seek.store(4000f64.to_bits(), Ordering::Relaxed);
        *sh.prev.lock().unwrap() = Some(a.clone());
        *sh.next.lock().unwrap() = Some(c.clone());
        let (out, speeds) = run(&mut d, &sh, 8192);
        assert!(speeds.iter().all(|&v| v == -1.0));
        let ta = a.frames() as i64;
        for (k, v) in out.iter().enumerate() {
            let k = k as i64;
            let want = if k <= 4000 { b.frame(4000 - k).0 } else { a.frame(ta - (k - 4000)).0 };
            assert_eq!(*v, want, "frame {k}");
        }
        assert_eq!(sh.current.lock().unwrap().0, 1);
        assert!(sh.went_back.load(Ordering::Relaxed));
        // The track left (b) is the one after now, in c's place (c followed
        // b, not a).
        assert!(Arc::ptr_eq(sh.next.lock().unwrap().as_ref().unwrap(), &b));
        assert_eq!(sh.edge.load(Ordering::Relaxed), 0);
        assert!(sh.playing.load(Ordering::Relaxed));
    }

    /// A 220 Hz tone that runs on across the join between `a` (`sa` s) and
    /// `b` (`sb` s), as one recording cut in two.
    fn spliced(sa: f64, sb: f64) -> (Arc<Track>, Arc<Track>) {
        spliced_at(220.0, sa, sb)
    }

    fn spliced_at(f: f64, sa: f64, sb: f64) -> (Arc<Track>, Arc<Track>) {
        let na = (sa * SR) as usize;
        let tone = move |i: usize| ((TAU * f * i as f64 / SR).sin() * 0.5) as f32;
        (track(tone, sa), track(move |i| tone(i + na), sb))
    }

    /// The biggest jump between neighbouring output samples: the tone at up
    /// to `speed` moves at most 0.5 * 2 pi * 220 * speed / SR a sample; a
    /// gap, a jump or a dip into silence at a join is far more.
    fn worst_step(out: &[f32]) -> f32 {
        out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }

    fn hold(sh: &Shared, t: &Arc<Track>, pos: f64, vel: f64) {
        *sh.hand.lock().unwrap() = (pos, vel, Instant::now(), track_id(t));
    }

    /// Freeing a decoded track (hundreds of MB) takes tens of ms: in the
    /// audio callback, the buffer would run dry. Whatever it lets go of (a
    /// neighbour the app has dropped, the track carried on from, one a
    /// needle drop leaves) waits in the graveyard for the app to free.
    #[test]
    fn the_callback_never_frees_a_track() {
        // Weak handles: a track is freed when its last strong one goes.
        let (a, b) = spliced(1.0, 1.0);
        let z = spliced(0.5, 0.5).0;
        let la = a.frames() as f64;
        let (mut d, sh) = deck(&a, 1.0);
        let (wz, wa) = (Arc::downgrade(&z), Arc::downgrade(&a));
        // z queued behind, b ahead; then the test lets go of its own z
        // and b (the app having let go): only the deck's side holds them.
        *sh.prev.lock().unwrap() = Some(z);
        *sh.next.lock().unwrap() = Some(b);
        sh.seek.store((la - 2000.0).to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, 1024);
        // The app takes z off the queue: the deck's neighbour is its last.
        drop(sh.prev.lock().unwrap().take());
        run(&mut d, &sh, 1024);
        // Played on over the join (b's start), and then the needle dropped
        // back onto a fresh track: a, b's neighbour, and z are let go of.
        run(&mut d, &sh, 4096);
        assert!(!Arc::ptr_eq(&d.track, &a), "carried on into b");
        drop(a);
        let fresh = spliced(0.5, 0.5).0;
        *sh.drop.lock().unwrap() = Some((fresh, 0.0));
        *sh.prev.lock().unwrap() = None;
        *sh.next.lock().unwrap() = None;
        run(&mut d, &sh, 1024);
        // Nothing the callback let go of was freed in it: each is waiting
        // in the graveyard (still alive) for the app to free elsewhere.
        assert!(wz.upgrade().is_some(), "z freed in the callback");
        let g = sh.graveyard.lock().unwrap();
        assert!(g.iter().any(|t| Arc::ptr_eq(t, &wz.upgrade().unwrap())), "z not in the graveyard");
        drop(g);
        // The app's sweep takes them; once it's let them go, they're gone.
        let gone: Vec<Arc<Track>> = std::mem::take(&mut *sh.graveyard.lock().unwrap());
        assert!(!gone.is_empty());
        drop(gone);
        drop(d);
        assert!(wz.upgrade().is_none() && wa.upgrade().is_none(), "freed once let go");
    }

    /// A hand scratching over a splice and back: the record runs on across
    /// the join into the next track and back into the first, sample-smooth
    /// both ways, following the hand given in the first track's frames the
    /// whole time (as the app gives it until it catches up), each track
    /// queued on the far side as it's left.
    #[test]
    fn hand_scratches_across_a_splice() {
        let (a, b) = spliced(1.0, 1.0);
        let la = a.frames() as f64;
        let (mut d, sh) = deck(&a, 1.0);
        sh.seek.store((la - 6000.0).to_bits(), Ordering::Relaxed);
        *sh.next.lock().unwrap() = Some(b.clone());
        run(&mut d, &sh, 1024);
        sh.grab.store(true, Ordering::Relaxed);
        // The hand: from 4000 frames before the join to 8000 past it, and
        // back, at up to about 2x, a buffer at a time.
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; 1024];
        let start = d.pos;
        let (mut max_pos, mut back_in_a) = (0.0f64, false);
        for k in 0..400 {
            let t = k as f64 * 512.0 / SR;
            let x = start + 12000.0 * (std::f64::consts::PI * t / 4.6).sin().powi(2) * if t < 4.6 { 1.0 } else { 0.0 };
            let v = 12000.0 * std::f64::consts::PI / 4.6 * (2.0 * std::f64::consts::PI * t / 4.6).sin();
            hold(&sh, &a, x.min(start + 12000.0), if t < 4.6 { v } else { 0.0 });
            d.render(&sh, &mut buf, Instant::now(), 0.0);
            out.extend(buf.chunks(2).map(|f| f[0]));
            let in_a = track_id(&d.track) == track_id(&a);
            let tape = if in_a { d.pos } else { la + d.pos };
            max_pos = max_pos.max(tape);
            if !in_a {
                // Over in b, a is queued behind (to come straight back).
                assert!(Arc::ptr_eq(sh.prev.lock().unwrap().as_ref().unwrap(), &a));
            } else if max_pos > la {
                back_in_a = true;
                assert!(Arc::ptr_eq(sh.next.lock().unwrap().as_ref().unwrap(), &b));
            }
        }
        assert!(max_pos > la + 4000.0, "reached {max_pos} (join at {la})");
        assert!(back_in_a, "never came back across");
        assert!(sh.current.lock().unwrap().0 >= 2);
        let worst = worst_step(&out);
        assert!(worst < 0.08, "a jump of {worst} in the output");
    }

    /// A steady hand drawing the tape through a splice at 1x, either way,
    /// in buffers of every size the device might use: the platter keeps
    /// pace the whole way through the join (never stalling, never swinging
    /// back, the record close behind the hand), and ends up on the far
    /// side. The hand is given in the starting track's frames throughout.
    #[test]
    fn a_steady_hand_through_the_join() {
        for (back, rate) in [(false, 1.0), (true, 1.0), (false, 0.3), (true, 0.3), (false, 0.05)] {
            for buf_frames in [128usize, 333, 512, 1024] {
                let (a, b) = spliced(1.0, 1.0);
                let la = a.frames() as f64;
                // Forwards from a into b, or backwards from b into a.
                let (from, to, start, dir) = if back { (&b, &a, 8000.0, -1.0) } else { (&a, &b, la - 8000.0, 1.0) };
                let (mut d, sh) = deck(from, 1.0);
                sh.seek.store(start.to_bits(), Ordering::Relaxed);
                if back {
                    *sh.prev.lock().unwrap() = Some(a.clone());
                } else {
                    *sh.next.lock().unwrap() = Some(b.clone());
                }
                sh.playing.store(false, Ordering::Relaxed);
                run(&mut d, &sh, 2048);
                sh.grab.store(true, Ordering::Relaxed);
                let mut buf = vec![0.0f32; 2 * buf_frames];
                let mut hand = start;
                let mut worst_lag = 0.0f64;
                let n = (16000.0 / rate) as usize / buf_frames;
                for k in 0..n {
                    hand += dir * rate * buf_frames as f64;
                    hold(&sh, from, hand, dir * rate * SR);
                    d.render(&sh, &mut buf, Instant::now(), 0.0);
                    // The record's place in the starting track's frames.
                    let rec = if Arc::ptr_eq(&d.track, from) { d.pos } else if back { d.pos - la } else { d.pos + la };
                    if k * buf_frames > 4000 {
                        assert!(d.speed * dir > 0.7 * rate && d.speed * dir < 1.3 * rate, "back {back}, {rate}x, {buf_frames}-frame buffers: speed {} at {rec}", d.speed);
                        worst_lag = worst_lag.max((hand - rec).abs());
                    }
                }
                assert!(Arc::ptr_eq(&d.track, to), "back {back}, {buf_frames}: never crossed");
                assert!(worst_lag < 1500.0, "back {back}, {buf_frames}: the record fell {worst_lag} frames behind the hand");
            }
        }
    }

    /// The hand given in the next track's frames (the app caught up while
    /// the record's still on this side): followed all the same.
    #[test]
    fn hand_in_the_neighbours_frames() {
        let (a, b) = spliced(1.0, 1.0);
        let la = a.frames() as f64;
        let (mut d, sh) = deck(&a, 1.0);
        sh.seek.store((la - 3000.0).to_bits(), Ordering::Relaxed);
        *sh.next.lock().unwrap() = Some(b.clone());
        run(&mut d, &sh, 1024);
        sh.grab.store(true, Ordering::Relaxed);
        // 1000 frames into b, given in b's frames.
        for _ in 0..80 {
            hold(&sh, &b, 1000.0, 0.0);
            run(&mut d, &sh, 512);
        }
        assert!(Arc::ptr_eq(&d.track, &b));
        assert!((d.pos - 1000.0).abs() < 2.0, "at {}", d.pos);
    }

    /// A throw over a splice: the record coasts on across the join (the
    /// motor bringing it back to speed in the next track), smoothly.
    #[test]
    fn a_throw_carries_across() {
        let (a, b) = spliced(1.0, 2.0);
        let la = a.frames() as f64;
        let (mut d, sh) = deck(&a, 1.0);
        sh.seek.store((la - 5000.0).to_bits(), Ordering::Relaxed);
        *sh.next.lock().unwrap() = Some(b.clone());
        run(&mut d, &sh, 1024);
        // Let go at 2.5x, half a second from the join.
        d.speed = 2.5;
        d.spinning_up = true;
        let (out, speeds) = run(&mut d, &sh, (0.6 * SR) as usize);
        assert!(Arc::ptr_eq(&d.track, &b));
        assert!(speeds.iter().all(|&v| v >= 1.0), "the throw stalled");
        assert_eq!(*speeds.last().unwrap(), 1.0);
        let worst = worst_step(&out);
        assert!(worst < 0.08, "a jump of {worst} in the output");
    }

    /// With nothing queued past the join (the tape's end, or a track not
    /// ready), the hand meets the end of the track and the record stops
    /// there, as before.
    #[test]
    fn hand_meets_the_end_without_a_neighbour() {
        let (a, _) = spliced(1.0, 1.0);
        let la = a.frames() as f64;
        let (mut d, sh) = deck(&a, 1.0);
        sh.seek.store((la - 2000.0).to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, 1024);
        sh.grab.store(true, Ordering::Relaxed);
        for _ in 0..80 {
            hold(&sh, &a, la + 5000.0, 0.0);
            run(&mut d, &sh, 512);
        }
        assert!(Arc::ptr_eq(&d.track, &a));
        assert!(d.pos <= la - 1.0);
        assert_eq!(sh.current.lock().unwrap().0, 0);
    }

    /// Off 1x, the interpolator reads on across the join into the next
    /// track: through the join the output is the tape's tone as truly as
    /// anywhere else, either way. (Reading silence past a track's end
    /// instead leaves a tick there, worst on high frequencies: on a 5 kHz
    /// tone, an error of about -24 dB right at the join.)
    #[test]
    fn varispeed_reads_across_the_join() {
        for vs in [1.08, -1.08, 0.92] {
            let (a, b) = spliced_at(5000.0, 0.5, 0.5);
            let la = a.frames() as f64;
            let (from, start) = if vs < 0.0 { (&b, 3000.0) } else { (&a, la - 3000.0) };
            let (mut d, sh) = deck(from, vs);
            sh.seek.store(start.to_bits(), Ordering::Relaxed);
            *sh.prev.lock().unwrap() = Some(a.clone());
            *sh.next.lock().unwrap() = Some(b.clone());
            let (out, _) = run(&mut d, &sh, 6000);
            assert!(!Arc::ptr_eq(&d.track, from), "{vs}: never crossed");
            // Output frame k is tape position tape0 + vs * k (a's frames).
            let tape0 = if vs < 0.0 { la + start } else { start };
            let join = (3000.0 / vs.abs()) as usize;
            let (mut near, mut far) = (0f32, 0f32);
            for (k, &v) in out.iter().enumerate().skip(100) {
                let p = tape0 + vs * k as f64;
                let e = (v - ((TAU * 5000.0 * p / SR).sin() * 0.5) as f32).abs();
                if k.abs_diff(join) < 200 { near = near.max(e) } else { far = far.max(e) }
            }
            assert!(near <= 1.5 * far.max(1e-4), "{vs}: off the tape's tone by {near} at the join, {far} elsewhere");
        }
    }

    /// Winding back: the same, at speed.
    #[test]
    fn wind_runs_back_gaplessly() {
        let a = track(|i| ((i % 101) as f32 / 101.0) - 0.5, 20.0);
        let b = track(|i| ((i % 89) as f32 / 89.0) - 0.4, 1.0);
        let (mut d, sh) = deck(&b, 1.0);
        sh.seek.store(20000f64.to_bits(), Ordering::Relaxed);
        *sh.prev.lock().unwrap() = Some(a.clone());
        sh.wind.store((-CUE_SPEED).to_bits(), Ordering::Relaxed);
        let (_, speeds) = run(&mut d, &sh, (1.0 * SR) as usize);
        assert_eq!(sh.current.lock().unwrap().0, 1);
        assert_eq!(sh.edge.load(Ordering::Relaxed), 0);
        // Never held at the join: once going back, the speed ran on
        // through it.
        let going = speeds.iter().position(|&v| v < -0.5).unwrap();
        assert!(speeds[going..].iter().all(|&v| v < -0.5));
    }

    /// Experiment: bars and momentary loudness through a direction flip and
    /// a hard scratch, as the app computes them (the file at the heard rate)
    /// vs measured on the speakers' actual output. Prints the worst
    /// differences (dB) in each band, and the momentary loudness.
    #[test]
    #[ignore]
    fn instruments_through_speed_changes() {
        use crate::rta::{Resolution, Response, Rta, bands};
        let mut x = 0x9e3779b97f4a7c15u64;
        let t = Arc::new(Track {
            name: "t".into(),
            sample_rate: SR as u32,
            samples: (0..(8.0 * SR) as usize)
                .flat_map(|i| {
                    let v = if std::env::var_os("NOISE").is_some() {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.4
                    } else {
                        // A chord of steady tones, 40 Hz to 8 kHz.
                        [40.0, 100.0, 250.0, 630.0, 1600.0, 4000.0, 8000.0]
                            .iter()
                            .map(|f| (0.08 * (TAU * f * i as f64 / SR).sin()) as f32)
                            .sum()
                    };
                    [v, v]
                })
                .collect(),
            info: Default::default(),
        });
        let names: Vec<&str> = bands(Resolution::Third).iter().map(|b| b.1).collect();
        for (name, speed_at) in [
            ("flip", Box::new(|f: usize| if f < 60 { 1.0 } else { -1.0 }) as Box<dyn Fn(usize) -> f64>),
            ("scratch", Box::new(|f: usize| if f < 60 { 1.0 } else { 3.0 * (TAU * 2.0 * f as f64 / 60.0).sin() })),
        ] {
            let (mut d, sh) = deck(&t, 1.0);
            let mut out: Vec<f32> = Vec::new();
            let mut buf = vec![0.0f32; 2 * 800];
            let (mut truth, mut app) = (Rta::new(), Rta::new());
            let (mut mt, mut ma) = (crate::meters::Meters::new(), crate::meters::Meters::new());
            let mut worst = vec![0.0f32; names.len()];
            let mut worst_m = 0.0f64;
            let mut quiet: Option<(f64, f64)> = None;
            for f in 0..240 {
                sh.varispeed.store(speed_at(f).to_bits(), Ordering::Relaxed);
                d.render(&sh, &mut buf, Instant::now(), 0.0);
                out.extend_from_slice(&buf);
                let rec = Track { name: "out".into(), sample_rate: SR as u32, samples: out.clone(), info: Default::default() };
                truth.update(&rec, rec.frames() as f64, 1.0 / 60.0, Resolution::Third, Response::Fast);
                mt.update(&rec, rec.frames() as f64, 1.0 / 60.0);
                // As the app does (main.rs frame()): silent below QUIET_SPEED,
                // fed silence on a running clock; rebased when sound returns.
                let silent = d.speed.abs() < QUIET_SPEED;
                let rate = if silent { SR } else { SR * d.speed.abs() };
                let (pos, end) = if silent {
                    let q = quiet.get_or_insert((d.pos, d.pos));
                    q.1 += 800.0 * rate / SR;
                    (q.1, q.0.floor() as i64)
                } else {
                    if quiet.take().is_some() {
                        app.rebase(d.pos);
                        ma.rebase(d.pos);
                    }
                    (d.pos, i64::MAX)
                };
                let heard = crate::analysis::Heard { track: &t, end, rate, limit: f64::INFINITY, before: None, after: None };
                app.update(&heard, pos, 1.0 / 60.0, Resolution::Third, Response::Fast);
                ma.update(&heard, pos, 1.0 / 60.0);
                if f >= 60 {
                    for i in 0..names.len() {
                        // Only where the truth reads above -60 dB (visible).
                        if truth.level[i] > -60.0 || app.level[i] > -60.0 {
                            let e = app.level[i].max(-60.0) - truth.level[i].max(-60.0);
                            if e.abs() > worst[i].abs() {
                                worst[i] = e;
                            }
                        }
                    }
                    if let (Some(a), Some(b)) = (ma.momentary, mt.momentary) {
                        worst_m = if (a - b).abs() > worst_m.abs() { a - b } else { worst_m };
                    }
                }
            }
            println!("{name}: worst app - truth per band (dB):");
            println!("  {}", names.iter().zip(&worst).map(|(n, w)| format!("{n}:{w:+.1}")).collect::<Vec<_>>().join(" "));
            println!("  momentary LUFS worst: {worst_m:+.2} dB");
        }
    }

    /// Noise shaped by `env` (seconds -> amplitude), deterministic.
    fn noise_track(secs: f64, seed: u64, env: impl Fn(f64) -> f32) -> Arc<Track> {
        let mut x = seed.wrapping_mul(0x9e3779b97f4a7c15) | 1;
        let samples = (0..(secs * SR) as usize)
            .flat_map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let v = ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 2.0 * env(i as f64 / SR);
                [v, v * 0.9]
            })
            .collect();
        Arc::new(Track { name: "t".into(), sample_rate: SR as u32, samples, info: Default::default() })
    }

    /// Play `t` through the deck at listening gain `db`, all of it; the
    /// recording.
    fn play_at(t: &Arc<Track>, db: f64) -> Track {
        let shared = Shared::new(t.clone(), 1.0, 10f64.powf(db / 20.0), false);
        let mut d = Deck::new(t.clone(), &shared, SR, 2);
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; 1024];
        while out.len() < t.samples.len() {
            d.render(&shared, &mut buf, Instant::now(), 0.0);
            out.extend_from_slice(&buf);
        }
        out.truncate(t.samples.len());
        Track { name: "out".into(), sample_rate: t.sample_rate, samples: out, info: Default::default() }
    }

    /// The mono switch: off, the speakers get the file's samples untouched;
    /// on, both get the channels' average; between, a ramp of MONO_RAMP_S
    /// with no step bigger than its share; and off again, exactly the file.
    #[test]
    fn mono_switch() {
        let (l, r) = (0.6f32, -0.2f32);
        let t = Arc::new(Track { name: "t".into(), sample_rate: SR as u32, samples: [l, r].repeat(48000), info: Default::default() });
        let shared = Shared::new(t.clone(), 1.0, 1.0, false);
        let mut d = Deck::new(t.clone(), &shared, SR, 2);
        let mut buf = vec![0.0f32; 1024];
        d.render(&shared, &mut buf, Instant::now(), 0.0);
        assert!(buf.chunks(2).all(|f| f[0] == l && f[1] == r), "stereo is untouched");
        shared.mono.store(true, Ordering::Relaxed);
        let mut out = Vec::new();
        for _ in 0..8 {
            d.render(&shared, &mut buf, Instant::now(), 0.0);
            out.extend_from_slice(&buf);
        }
        let m = 0.5 * (l + r);
        let ramp = (MONO_RAMP_S * SR) as usize;
        let step = (l - m) / ramp as f32;
        assert!(out.chunks(2).collect::<Vec<_>>().windows(2).all(|w| (w[1][0] - w[0][0]).abs() <= step * 1.01), "no click");
        assert!(out[2 * (ramp + 1)..].chunks(2).all(|f| (f[0] - m).abs() < 1e-6 && (f[1] - m).abs() < 1e-6), "mono: the average");
        shared.mono.store(false, Ordering::Relaxed);
        for _ in 0..4 {
            d.render(&shared, &mut buf, Instant::now(), 0.0);
        }
        assert!(buf.chunks(2).all(|f| f[0] == l && f[1] == r), "back to stereo: exactly the file");
    }

    /// A gain change is a ramp even in decibels over the time asked: every
    /// sample's change the same in dB, halfway in dB at half the time, and
    /// it lands exactly on the target.
    #[test]
    fn gain_ramps_without_steps() {
        let t = Arc::new(Track { name: "t".into(), sample_rate: SR as u32, samples: vec![0.5; 2 * 48000], info: Default::default() });
        let shared = Shared::new(t.clone(), 1.0, 1.0, false);
        let mut d = Deck::new(t.clone(), &shared, SR, 2);
        let mut buf = vec![0.0f32; 1024];
        d.render(&shared, &mut buf, Instant::now(), 0.0);
        assert!(buf.iter().all(|&v| v == 0.5), "unity is untouched");
        shared.gain_ramp.store(0.03f64.to_bits(), Ordering::Relaxed);
        shared.gain.store(0.1f64.to_bits(), Ordering::Relaxed);
        let mut out = Vec::new();
        for _ in 0..4 {
            d.render(&shared, &mut buf, Instant::now(), 0.0);
            out.extend(buf.chunks(2).map(|f| f[0] as f64));
        }
        let max_step = out.windows(2).map(|w| (w[1] / w[0]).ln().abs()).fold(0.0, f64::max);
        let allowed = 0.1f64.ln().abs() / (0.03 * SR) * 1.01;
        assert!(max_step <= allowed, "step {max_step} > {allowed}");
        let half = (0.015 * SR) as usize;
        let mid = 0.5 * 0.1f64.sqrt(); // -10 dB of the -20
        assert!((out[half] / mid).ln().abs() < 0.01, "halfway {} (want {mid})", out[half]);
        let reach = (0.03 * SR) as usize + 2;
        assert!((out[reach] - 0.05).abs() < 1e-6 && (out[out.len() - 1] - 0.05).abs() < 1e-6, "{} {}", out[reach], out[out.len() - 1]);
    }

    /// Level matching, measured on what the speakers get: a tape of three
    /// tracks at different loudness, at the tape's gain, measures -18.0 LUFS
    /// (+-0.1) as a whole, and each track keeps its loudness relative to the
    /// others. A quiet tape with a loud transient is boosted only until its
    /// true peak reaches -1 dBTP.
    #[test]
    fn level_matching_measures_true() {
        use crate::meters::{FileLoudness, tape_loudness};
        let tracks = [
            noise_track(8.0, 1, |_| 0.30),
            noise_track(8.0, 2, |t| 0.08 + 0.05 * (t * 2.0).sin() as f32),
            noise_track(8.0, 3, |_| 0.15),
        ];
        let inputs: Vec<FileLoudness> = tracks.iter().map(|t| FileLoudness::analyze(t)).collect();
        let (lufs, peak) = tape_loudness(&inputs.iter().map(|l| (l.gate_blocks.clone(), l.true_peak_db)).collect::<Vec<_>>()).unwrap();
        let (g, limited) = crate::match_gain(lufs, peak);
        assert!(!limited);
        let outputs: Vec<FileLoudness> = tracks.iter().map(|t| FileLoudness::analyze(&play_at(t, g))).collect();
        let (out_lufs, out_peak) = tape_loudness(&outputs.iter().map(|l| (l.gate_blocks.clone(), l.true_peak_db)).collect::<Vec<_>>()).unwrap();
        println!("tape {lufs:.2} LUFS, gain {g:+.2} dB -> {out_lufs:.2} LUFS, peak {out_peak:.2} dBTP");
        assert!((out_lufs - crate::LEVEL_TARGET_LUFS).abs() < 0.1, "{out_lufs}");
        for (i, o) in inputs.iter().zip(&outputs) {
            let d = o.integrated.unwrap() - i.integrated.unwrap();
            assert!((d - g).abs() < 0.05, "track moved {d:.3} dB, tape gain {g:.3}");
        }

        // Quiet, with one loud crack: boosted until the crack's true peak
        // reaches -1 dBTP, and no further.
        let quiet = noise_track(8.0, 4, |t| if (4.0..4.002).contains(&t) { 0.4 } else { 0.01 });
        let q = FileLoudness::analyze(&quiet);
        let (lufs, peak) = tape_loudness(&[(q.gate_blocks.clone(), q.true_peak_db)]).unwrap();
        let (g, limited) = crate::match_gain(lufs, peak);
        let out = FileLoudness::analyze(&play_at(&quiet, g));
        println!("quiet tape {lufs:.2} LUFS, peak {peak:.2}: gain {g:+.2} dB (limited {limited}) -> peak {:.2} dBTP", out.true_peak_db);
        assert!(limited && g > 0.0 && (out.true_peak_db - crate::LEVEL_PEAK_CEILING).abs() < 0.05, "{}", out.true_peak_db);

        // Already over the ceiling (intersample overs): no boost at all;
        // its peaks pass as they are, as in raw.
        let hot = noise_track(8.0, 5, |t| if (4.0..4.002).contains(&t) { 0.95 } else { 0.01 });
        let h = FileLoudness::analyze(&hot);
        let (lufs, peak) = tape_loudness(&[(h.gate_blocks.clone(), h.true_peak_db)]).unwrap();
        let (g, limited) = crate::match_gain(lufs, peak);
        println!("hot quiet tape {lufs:.2} LUFS, peak {peak:.2}: gain {g:+.2} dB (limited {limited})");
        assert!(limited && g == 0.0);
    }

    /// At 1x on the file's own rate, the speakers get the file's samples
    /// exactly.
    #[test]
    fn deck_1x_is_bit_exact() {
        let t = track(noise, 1.0);
        let (mut d, sh) = deck(&t, 1.0);
        let (out, _) = run(&mut d, &sh, 20000);
        assert!(out.iter().enumerate().all(|(i, &v)| v == t.samples[2 * i]));
    }

    /// A new set speed: the motor takes it there at 1x per SPIN_UP_S (+8%
    /// in 12 ms), then holds it exactly; the output is the file played
    /// 8% faster, exact to better than -140 dB.
    #[test]
    fn deck_holds_varispeed_exactly() {
        let f = 1000.0;
        let t = track(|i| (0.5 * (TAU * f * i as f64 / SR).sin()) as f32, 2.0);
        let (mut d, sh) = deck(&t, 1.0);
        run(&mut d, &sh, 4096);
        sh.varispeed.store(1.08f64.to_bits(), Ordering::Relaxed);
        let ramp = (0.08 * SPIN_UP_S * SR) as usize; // 529 frames
        run(&mut d, &sh, ramp + 1);
        assert_eq!(d.speed, 1.08);
        let p0 = d.pos;
        let (out, _) = run(&mut d, &sh, 30000);
        let (mut err, mut sig) = (0.0, 0.0);
        for (j, &y) in out.iter().enumerate() {
            let want = 0.5 * (TAU * f * (p0 + j as f64 * 1.08) / SR).sin();
            err += (y as f64 - want).powi(2);
            sig += want * want;
        }
        let db = 10.0 * (err / sig).log10();
        assert!(db < -140.0, "{db:.1} dB");
    }

    /// Back to 1x after varispeed: on the sample grid again, bit-exact.
    #[test]
    fn deck_returns_to_bit_exact() {
        let t = track(noise, 2.0);
        let (mut d, sh) = deck(&t, 1.0);
        sh.varispeed.store(1.037f64.to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, 10000);
        sh.varispeed.store(1.0f64.to_bits(), Ordering::Relaxed);
        run(&mut d, &sh, 2048);
        assert_eq!(d.speed, 1.0);
        assert_eq!(d.pos, d.pos.round());
        let p0 = d.pos as usize;
        let (out, _) = run(&mut d, &sh, 4096);
        assert!(out.iter().enumerate().all(|(i, &v)| v == t.samples[2 * (p0 + i)]));
    }

    /// Reverse: the platter ramps through a stop to -1x (0.3 s), plays the
    /// file backwards, and stops at the start with play off.
    #[test]
    fn deck_reverses_to_the_start() {
        let t = track(noise, 1.0);
        let (mut d, sh) = deck(&t, 1.0);
        run(&mut d, &sh, 22050);
        sh.varispeed.store((-1.0f64).to_bits(), Ordering::Relaxed);
        let (_, speeds) = run(&mut d, &sh, (2.0 * SPIN_UP_S * SR) as usize + 512);
        assert_eq!(*speeds.last().unwrap(), -1.0);
        let p0 = d.pos;
        let (out, _) = run(&mut d, &sh, 2000);
        // Backwards through the file, bit-exact.
        assert_eq!(p0, p0.round());
        let i0 = p0 as usize;
        assert!(out.iter().enumerate().all(|(j, &v)| v == t.samples[2 * (i0 - j)]));
        run(&mut d, &sh, 30000);
        assert_eq!(d.pos, 0.0);
        assert_eq!(d.speed, 0.0);
        assert!(!sh.playing.load(Ordering::Relaxed));
    }

    /// Pause at +8%: the motor brings it to a stop at the same torque
    /// (1.08 x 0.15 s).
    #[test]
    fn deck_pauses_from_varispeed() {
        let t = track(noise, 2.0);
        let (mut d, sh) = deck(&t, 1.08);
        run(&mut d, &sh, 4096);
        sh.playing.store(false, Ordering::Relaxed);
        let frames = (1.08 * SPIN_UP_S * SR) as usize;
        run(&mut d, &sh, frames - 512);
        assert!(d.speed > 0.0);
        run(&mut d, &sh, 1024);
        assert_eq!(d.speed, 0.0);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["10 b.wav", "2 a.wav", "01 c.wav", "1 d.wav", "Track 11", "track 9"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["1 d.wav", "01 c.wav", "2 a.wav", "10 b.wav", "track 9", "Track 11"]);
    }
}

#[cfg(test)]
mod aiff_tests {
    use super::*;
    use crate::aiff::tests::{chunk, comm, form};

    /// An ID3v2.3 tag with text frames.
    fn id3(frames: &[(&[u8; 4], &str)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, text) in frames {
            body.extend(*id);
            body.extend((text.len() as u32 + 1).to_be_bytes());
            body.extend([0, 0, 0]); // flags; ISO-8859-1
            body.extend(text.as_bytes());
        }
        let n = body.len();
        let mut t = b"ID3\x03\x00\x00".to_vec();
        t.extend((0..4).rev().map(|k| ((n >> (7 * k)) & 0x7f) as u8));
        t.extend(body);
        t
    }

    /// A Bandcamp AIFF's layout, tags in the ID3 chunk after the sound.
    #[test]
    fn tags_from_the_id3_chunk() {
        let tag = id3(&[(b"TIT2", "Arcana"), (b"TPE1", "Bladeblanc & Slyng"), (b"TALB", "Quiet Folds"), (b"TYER", "2026"), (b"TRCK", "2")]);
        let mut ss = vec![0u8; 8];
        ss.extend([0u8; 4]);
        let file = form(false, &[chunk(b"COMT", b"odd-length comment"), chunk(b"COMM", &comm(2, 1, 16, 44100, None)), chunk(b"SSND", &ss), chunk(b"ID3 ", &tag)]);
        let mut c = std::io::Cursor::new(&file);
        let h = crate::aiff::header(&mut c).unwrap();
        assert_eq!(crate::aiff::id3_bytes(&mut c, &h).as_deref(), Some(&tag[..]));
        let rev = read_id3(&tag).unwrap();
        let mut info = FileInfo::default();
        let (_, number) = apply_tags(&mut info, rev.tags());
        assert_eq!(info.title.as_deref(), Some("Arcana"));
        assert_eq!(info.artist.as_deref(), Some("Bladeblanc & Slyng"));
        assert_eq!(info.album.as_deref(), Some("Quiet Folds"));
        assert_eq!((info.year, number), (Some(2026), Some(2)));
    }
}

//! Decoding (symphonia) and playback (cpal) with a sample-accurate clock.
//!
//! The whole track is decoded into memory as interleaved stereo f32. The audio
//! callback reads straight from that buffer and publishes where it is; the
//! renderer uses that to know exactly which samples are reaching the speakers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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
}

impl FileInfo {
    /// e.g. "24-bit PCM", "32-bit float", "16-bit", "320 kbps", "VBR 245 kbps".
    pub fn encoding(&self) -> String {
        let pcm = self.codec.starts_with("pcm");
        let float = self.codec.starts_with("pcm_f");
        // Lossless formats state a bit depth; lossy ones only a bitrate.
        match (self.bits, self.kbps) {
            (Some(b), _) if float => format!("{b}-bit float"),
            (Some(b), _) if pcm => format!("{b}-bit PCM"),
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

pub fn decode(path: &Path) -> Result<Track, String> {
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
        container: path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_uppercase())
            .unwrap_or_default(),
        bits: params.bits_per_sample,
        channels: params.channels.map_or(0, |c| c.count()),
        codec,
        ..Default::default()
    };
    // Later tags (the container's own) win over earlier ones.
    for t in &tags {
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
            _ => {}
        }
    }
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
    pub secs: Option<f64>,
    disc: Option<u32>,
    number: Option<u32>,
}

const AUDIO_EXTS: [&str; 4] = ["wav", "wave", "flac", "mp3"];

/// Leading number of a tag like "3", "03" or "3/12".
fn tag_number(v: &str) -> Option<u32> {
    let d: String = v.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// Read a file's tags and length without decoding it. `None` if it isn't
/// audio symphonia can open.
pub fn probe_entry(path: &Path) -> Option<TapeEntry> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    if !AUDIO_EXTS.contains(&ext.as_str()) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(&ext);
    let mut probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .ok()?;
    let mut tags: Vec<symphonia::core::meta::Tag> = Vec::new();
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current().cloned()) {
        tags.extend(rev.tags().iter().cloned());
    }
    let mut format = probed.format;
    if let Some(rev) = format.metadata().current() {
        tags.extend(rev.tags().iter().cloned());
    }
    let params = &format.default_track()?.codec_params;
    let secs = match (params.n_frames, params.sample_rate) {
        (Some(n), Some(sr)) if sr > 0 => Some(n as f64 / sr as f64),
        _ => None,
    };
    let (mut info, mut disc, mut number) = (FileInfo::default(), None, None);
    for t in &tags {
        use symphonia::core::meta::StandardTagKey as K;
        let v: String = t.value.to_string().chars().filter(|c| !c.is_control()).collect();
        let v = v.trim().to_string();
        if v.is_empty() {
            continue;
        }
        match t.std_key {
            Some(K::TrackTitle) => info.title = Some(v),
            Some(K::Artist) => info.artist = Some(v),
            Some(K::TrackNumber) => number = tag_number(&v),
            Some(K::DiscNumber) => disc = tag_number(&v),
            _ => {}
        }
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let title = if info.title.is_some() { info.title.clone().unwrap() } else { stem };
    Some(TapeEntry { path: path.to_path_buf(), title, artist: info.artist, secs, disc, number })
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
pub fn tape_from(paths: &[PathBuf]) -> Vec<TapeEntry> {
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
                let found: Vec<TapeEntry> = ps.iter().filter_map(|p| probe_entry(p)).collect();
                if found.len() < n {
                    eprintln!("{}: {} of {n} entries not found or not playable", l.display(), n - found.len());
                }
                listed.extend(found);
            }
            Err(e) => eprintln!("{}: {e}", l.display()),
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
    let mut tape: Vec<TapeEntry> = files.iter().filter_map(|p| probe_entry(p)).collect();
    let name = |e: &TapeEntry| e.path.to_string_lossy().into_owned();
    if !tape.is_empty() && tape.iter().all(|e| e.number.is_some()) {
        tape.sort_by(|a, b| {
            (a.disc.unwrap_or(1), a.number).cmp(&(b.disc.unwrap_or(1), b.number)).then_with(|| natural_cmp(&name(a), &name(b)))
        });
    } else {
        tape.sort_by(|a, b| natural_cmp(&name(a), &name(b)));
    }
    listed.extend(tape);
    listed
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
    /// Pending seek target as f64 bits; u64::MAX means none.
    seek: AtomicU64,
    clock: Mutex<ClockSnap>,
    /// Track to continue into, sample-for-sample, when the current one ends
    /// (same sample rate only).
    next: Mutex<Option<Arc<Track>>>,
    /// The track the callback is playing now, with its generation.
    current: Mutex<(u64, Arc<Track>)>,
    /// A hand is on the record: the platter follows `hand` instead of the
    /// motor.
    grab: AtomicBool,
    /// Where the hand holds the record (frames), its velocity (frames/s),
    /// and when that was measured.
    hand: Mutex<(f64, f64, Instant)>,
}

/// Audio buffer size requested from the device (frames): about 12 ms.
const BUFFER_FRAMES: u32 = 512;

/// Turntable feel: the motor changes the platter's speed by 1x over this
/// long (s), toward 1x when playing or a stop when paused, like a
/// high-torque direct-drive deck: after the hand lets go, and on play /
/// pause.
const SPIN_UP_S: f64 = 0.15;
/// The platter follows the hand through this much smoothing (s), so speed
/// changes at the screen's frame rate don't step audibly.
const HAND_SMOOTH_S: f64 = 0.008;
/// Under the hand, the record closes any gap to where the hand holds it
/// within about this long (s), on top of matching the hand's velocity.
const HAND_CATCH_S: f64 = 0.02;
/// The hand's position is extrapolated at most this far (s) past its last
/// reading.
const HAND_AHEAD_S: f64 = 0.05;
/// Fastest the hand can spin the record (times normal speed).
pub const MAX_SPEED: f64 = 8.0;
/// Below this speed the output fades out: a record held still (or barely
/// moving) is silent, not a frozen sample value.
pub const QUIET_SPEED: f64 = 0.06;
/// Anti-aliasing kernels for these speeds; the kernel for the next faster
/// speed is used.
const SPEED_STEPS: [f64; 7] = [1.0, 1.5, 2.0, 3.0, 4.0, 6.0, MAX_SPEED];

pub struct Player {
    /// The track being heard (it changes over to a queued track only once
    /// that track's first sample reaches the speakers).
    pub track: Arc<Track>,
    /// True when the device refused the file's rate and we resample.
    pub resampled: bool,
    generation: u64,
    shared: Arc<Shared>,
    _stream: cpal::Stream,
}

impl Player {
    pub fn new(track: Arc<Track>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no audio output device")?;

        // Prefer the file's own rate (bit-exact playback). PipeWire/Pulse via ALSA
        // accept any rate; fall back to the device default plus resampling if not.
        let want = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(track.sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(true),
            seek: AtomicU64::new(u64::MAX),
            clock: Mutex::new(ClockSnap {
                pos: 0.0,
                at: Instant::now(),
                latency: 0.0,
                speed: 0.0,
                generation: 0,
            }),
            next: Mutex::new(None),
            current: Mutex::new((0, track.clone())),
            grab: AtomicBool::new(false),
            hand: Mutex::new((0.0, 0.0, Instant::now())),
        });

        // Small buffers keep the record responsive under a hand (and the
        // displays close to what's heard); fall back to the device's own
        // buffer size if it won't take them.
        let small = |c: &cpal::StreamConfig| cpal::StreamConfig { buffer_size: cpal::BufferSize::Fixed(BUFFER_FRAMES), ..c.clone() };
        let open = |c: &cpal::StreamConfig| {
            build(&device, &small(c), track.clone(), shared.clone()).or_else(|_| build(&device, c, track.clone(), shared.clone()))
        };
        let (stream, device_rate) = match open(&want) {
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
        Ok(Self { track, resampled, generation: 0, shared, _stream: stream })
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

    /// True once the queued track has started reaching the speakers; `track`
    /// is then that track. Call once per frame.
    pub fn poll_advance(&mut self) -> bool {
        let snap = *self.shared.clock.lock().unwrap();
        if snap.generation == self.generation {
            return false;
        }
        let (generation, track) = self.shared.current.lock().unwrap().clone();
        let heard = snap.pos + (self.elapsed(&snap) - snap.latency) * track.sample_rate as f64 * snap.speed;
        if generation != snap.generation || heard < 0.0 {
            return false;
        }
        self.track = track;
        self.generation = generation;
        true
    }

    /// True when the current track has played to its end with nothing queued.
    pub fn finished(&self) -> bool {
        !self.is_playing()
            && self.shared.clock.lock().unwrap().generation == self.generation
            && self.audible_pos() >= self.track.frames() as f64 - 1.0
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
        *self.shared.hand.lock().unwrap() = (pos, vel, Instant::now());
    }

    /// Where the callback is reading now (frames), without the output
    /// latency: the record's position under the needle as the engine sees it.
    pub fn engine_pos(&self) -> f64 {
        let snap = *self.shared.clock.lock().unwrap();
        snap.pos + self.elapsed(&snap) * self.track.sample_rate as f64 * snap.speed
    }

    /// Whether the speakers are getting silence: paused, stopped at the
    /// end, or the record held (or barely moving) under a hand. The output
    /// fades out below QUIET_SPEED, so that's the line.
    pub fn output_silent(&self) -> bool {
        self.shared.clock.lock().unwrap().speed.abs() < QUIET_SPEED
    }

    pub fn toggle_pause(&self) {
        self.shared.playing.fetch_xor(true, Ordering::Relaxed);
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    pub fn seek_to(&self, frames: f64) {
        let f = frames.clamp(0.0, self.track.frames() as f64);
        self.shared.seek.store(f.to_bits(), Ordering::Relaxed);
    }

    /// Track position (in frames, fractional) of the sample being heard right now.
    pub fn audible_pos(&self) -> f64 {
        let snap = *self.shared.clock.lock().unwrap();
        let sr = self.track.sample_rate as f64;
        let mut p = snap.pos + (self.elapsed(&snap) - snap.latency) * sr * snap.speed;
        if snap.generation != self.generation {
            // The callback has moved on to the queued track, but its first
            // samples haven't reached the speakers yet: still the old tail.
            p += self.track.frames() as f64;
        }
        p.clamp(0.0, self.track.frames() as f64)
    }
}

fn build(
    device: &cpal::Device,
    cfg: &cpal::StreamConfig,
    track: Arc<Track>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String> {
    let channels = cfg.channels as usize;
    let dev_sr = cfg.sample_rate.0 as f64;
    // File frames to advance per device frame at normal speed. When rates
    // match this is 1.0, the position stays an integer, and samples pass
    // through untouched.
    let step = track.sample_rate as f64 / dev_sr;
    // Otherwise (resampling, or the record moving at another speed under a
    // hand): band-limited interpolation, low-passed below the lower of the
    // two Nyquist frequencies, and lower still the faster the record turns,
    // so a fast spin doesn't alias.
    let base_cut = 0.5 * (1.0 / step).min(1.0);
    let kernels: Vec<SincTable> = SPEED_STEPS.iter().map(|v| SincTable::new(base_cut / v)).collect();
    let mut pos: f64 = 0.0;
    // DIRGE_MUTE=1: output silence but keep the clock running (for testing).
    let mute = std::env::var_os("DIRGE_MUTE").is_some_and(|v| v != "0");
    let mut track = track;
    let mut total = track.frames() as f64;
    let mut generation: u64 = 0;
    // Platter speed, and whether the motor is bringing it to speed (or to a
    // stop) after a hand let go or play / pause.
    let mut speed: f64 = 1.0;
    let mut spinning_up = false;
    let mut was_grabbed = false;
    let mut was_playing = shared.playing.load(Ordering::Relaxed);
    let hand_k = 1.0 - (-1.0 / (HAND_SMOOTH_S * dev_sr)).exp();
    let torque = 1.0 / (SPIN_UP_S * dev_sr);

    device
        .build_output_stream(
            cfg,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let seek = shared.seek.swap(u64::MAX, Ordering::Relaxed);
                if seek != u64::MAX {
                    pos = f64::from_bits(seek);
                }
                let grab = shared.grab.load(Ordering::Relaxed);
                let (hand_pos, hand_vel, hand_at) = *shared.hand.lock().unwrap();
                let file_sr = track.sample_rate as f64;
                let now = Instant::now();
                let playing = shared.playing.load(Ordering::Relaxed);
                let motor = playing && pos < total;
                // Letting go hands the platter, at whatever speed the hand
                // left it, to the motor: it pulls it to 1x when playing and
                // to a stop when paused, at the same torque either way, so a
                // throw carries the same weight whether or not it's playing.
                // Play / pause is the same motor starting or stopping.
                if (was_grabbed && !grab) || playing != was_playing {
                    spinning_up = true;
                }
                was_grabbed = grab;
                was_playing = playing;
                let goal = if motor { 1.0 } else { 0.0 };
                if !grab && !spinning_up {
                    speed = goal;
                }
                let ts = info.timestamp();
                let latency = ts
                    .playback
                    .duration_since(&ts.callback)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                if let Ok(mut c) = shared.clock.try_lock() {
                    *c = ClockSnap { pos, at: now, latency, speed, generation };
                }
                let ahead0 = now.saturating_duration_since(hand_at).as_secs_f64();

                for (n, frame) in data.chunks_exact_mut(channels).enumerate() {
                    if grab {
                        // Where the hand is now (extrapolated a little past its
                        // last reading), and the speed that keeps up with it.
                        let ahead = (ahead0 + n as f64 / dev_sr).min(HAND_AHEAD_S);
                        let target = hand_pos + hand_vel * ahead;
                        let want = (hand_vel + (target - pos) / HAND_CATCH_S) / file_sr;
                        speed += (want.clamp(-MAX_SPEED, MAX_SPEED) - speed) * hand_k;
                    } else if spinning_up {
                        speed += (goal - speed).clamp(-torque, torque);
                        if speed == goal {
                            spinning_up = false;
                            if speed == 1.0 && step == 1.0 {
                                // Back on the sample grid: bit-exact again.
                                pos = pos.round();
                            }
                        }
                    }
                    let (l, r) = if speed != 0.0 {
                        let i = pos.floor();
                        let t = pos - i;
                        let s = if t == 0.0 && step == 1.0 && speed == 1.0 {
                            track.frame(i as i64)
                        } else {
                            let v = speed.abs();
                            let k = SPEED_STEPS.iter().position(|&x| v <= x).unwrap_or(SPEED_STEPS.len() - 1);
                            kernels[k].at(&track, i as i64, t)
                        };
                        let g = (speed.abs() / QUIET_SPEED).min(1.0) as f32;
                        pos += step * speed;
                        if grab || spinning_up {
                            // Under the hand the record stays on this track.
                            pos = pos.clamp(0.0, (total - 1.0).max(0.0));
                        } else if pos >= total {
                            // Gapless: carry straight on into the queued track.
                            if let Some(n) = shared.next.try_lock().ok().and_then(|mut n| n.take()) {
                                pos -= total;
                                track = n;
                                total = track.frames() as f64;
                                generation += 1;
                                *shared.current.lock().unwrap() = (generation, track.clone());
                            } else {
                                speed = 0.0;
                            }
                        }
                        (s.0 * g, s.1 * g)
                    } else {
                        (0.0, 0.0)
                    };
                    let (l, r) = if mute { (0.0, 0.0) } else { (l, r) };
                    frame[0] = l;
                    if channels > 1 {
                        frame[1] = r;
                    }
                    for x in frame.iter_mut().skip(2) {
                        *x = 0.0;
                    }
                }
                if pos >= total {
                    shared.playing.store(false, Ordering::Relaxed);
                }
            },
            |e| eprintln!("audio stream error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// Windowed-sinc interpolation kernel for resampling: a Kaiser-windowed sinc
/// (beta 9, about 90 dB stopband), cut off at `cutoff` (fraction of the input
/// rate), tabulated at PHASES fractional positions and linearly interpolated
/// between them. Each row is normalized to unity gain at DC.
struct SincTable {
    rows: Vec<[f32; 2 * SINC_HALF]>,
}

const SINC_HALF: usize = 32;
const SINC_PHASES: usize = 256;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

impl SincTable {
    fn new(cutoff: f64) -> Self {
        let fc = cutoff * 0.97; // leave a little transition band
        let beta = 9.0;
        let half = SINC_HALF as f64;
        let rows = (0..=SINC_PHASES)
            .map(|p| {
                let frac = p as f64 / SINC_PHASES as f64;
                let mut row = [0.0f64; 2 * SINC_HALF];
                for (k, v) in row.iter_mut().enumerate() {
                    // Distance from the output position to input sample i - HALF + 1 + k.
                    let t = (k as f64 - half + 1.0) - frac;
                    let x = 2.0 * fc * t;
                    let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                    let r = t / half;
                    let w = if r.abs() < 1.0 { bessel_i0(beta * (1.0 - r * r).sqrt()) / bessel_i0(beta) } else { 0.0 };
                    *v = 2.0 * fc * sinc * w;
                }
                let sum: f64 = row.iter().sum();
                row.map(|v| (v / sum) as f32)
            })
            .collect();
        Self { rows }
    }

    /// Interpolated stereo frame at track position `i + frac`.
    #[inline]
    fn at(&self, track: &Track, i: i64, frac: f64) -> (f32, f32) {
        let x = frac * SINC_PHASES as f64;
        let p = (x.floor() as usize).min(SINC_PHASES - 1);
        let w = (x - p as f64) as f32;
        let (a, b) = (&self.rows[p], &self.rows[p + 1]);
        let (mut l, mut r) = (0.0f32, 0.0f32);
        let base = i - SINC_HALF as i64 + 1;
        for k in 0..2 * SINC_HALF {
            let c = a[k] + (b[k] - a[k]) * w;
            let (sl, sr) = track.frame(base + k as i64);
            l += sl * c;
            r += sr * c;
        }
        (l, r)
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
mod tests {
    use super::natural_cmp;

    #[test]
    fn natural_order() {
        let mut v = vec!["10 b.wav", "2 a.wav", "01 c.wav", "1 d.wav", "Track 11", "track 9"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["1 d.wav", "01 c.wav", "2 a.wav", "10 b.wav", "track 9", "Track 11"]);
    }

    use super::*;

    /// Resampling a 1 kHz sine from 44.1 to 48 kHz: the output matches the
    /// exact sine at the new rate to better than -90 dB.
    #[test]
    fn sinc_resampler_is_clean() {
        let (sr_in, sr_out) = (44100.0f64, 48000.0f64);
        let f = 1000.0;
        let n = 44100;
        let samples: Vec<f32> = (0..n)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * f * i as f64 / sr_in).sin() as f32 * 0.5;
                [v, v]
            })
            .collect();
        let t = Track { name: "t".into(), sample_rate: sr_in as u32, samples, info: Default::default() };
        let step = sr_in / sr_out;
        let k = SincTable::new(0.5 * (1.0 / step).min(1.0));
        let mut err = 0.0f64;
        let mut sig = 0.0f64;
        for j in 1000..40000 {
            let pos = j as f64 * step;
            let (l, _) = k.at(&t, pos.floor() as i64, pos - pos.floor());
            let want = (2.0 * std::f64::consts::PI * f * j as f64 / sr_out).sin() * 0.5;
            err += (l as f64 - want).powi(2);
            sig += want * want;
        }
        let db = 10.0 * (err / sig).log10();
        println!("resampler error: {db:.1} dB");
        assert!(db < -90.0, "{db}");
    }
}

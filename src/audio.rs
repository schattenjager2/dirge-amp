//! Decoding (symphonia) and playback (cpal) with a sample-accurate clock.
//!
//! The whole track is decoded into memory as interleaved stereo f32. The audio
//! callback reads straight from that buffer and publishes where it is; the
//! renderer uses that to know exactly which samples are reaching the speakers.

use std::path::Path;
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

/// Snapshot published by the audio callback each time it runs.
#[derive(Clone, Copy)]
struct ClockSnap {
    /// Track position (frames) of the first sample written in that callback.
    pos: f64,
    /// When the callback ran.
    at: Instant,
    /// Seconds between the callback and those samples reaching the DAC.
    latency: f64,
    playing: bool,
}

struct Shared {
    playing: AtomicBool,
    /// Pending seek target as f64 bits; u64::MAX means none.
    seek: AtomicU64,
    clock: Mutex<ClockSnap>,
}

pub struct Player {
    pub track: Arc<Track>,
    /// True when the device refused the file's rate and we resample.
    pub resampled: bool,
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
            clock: Mutex::new(ClockSnap { pos: 0.0, at: Instant::now(), latency: 0.0, playing: false }),
        });

        let (stream, device_rate) = match build(&device, &want, track.clone(), shared.clone()) {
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
                (build(&device, &cfg, track.clone(), shared.clone())?, cfg.sample_rate.0)
            }
        };
        stream.play().map_err(|e| e.to_string())?;
        if device_rate != track.sample_rate {
            eprintln!("output: {device_rate} Hz (resampled)");
        }
        let resampled = device_rate != track.sample_rate;
        Ok(Self { track, resampled, shared, _stream: stream })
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
        let now = Instant::now();
        let elapsed = if snap.playing { now.duration_since(snap.at).as_secs_f64() } else { 0.0 };
        let p = snap.pos + (elapsed - snap.latency) * sr;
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
    // File frames to advance per device frame. When rates match this is 1.0,
    // the position stays an integer, and samples pass through untouched.
    let step = track.sample_rate as f64 / cfg.sample_rate.0 as f64;
    // Otherwise: band-limited interpolation, low-passed below the lower of
    // the two Nyquist frequencies.
    let sinc = (step != 1.0).then(|| SincTable::new(0.5 * (1.0 / step).min(1.0)));
    let mut pos: f64 = 0.0;
    // DIRGE_MUTE=1: output silence but keep the clock running (for testing).
    let mute = std::env::var_os("DIRGE_MUTE").is_some_and(|v| v != "0");
    let total = track.frames() as f64;

    device
        .build_output_stream(
            cfg,
            move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let seek = shared.seek.swap(u64::MAX, Ordering::Relaxed);
                if seek != u64::MAX {
                    pos = f64::from_bits(seek);
                }
                let playing = shared.playing.load(Ordering::Relaxed) && pos < total;
                let ts = info.timestamp();
                let latency = ts
                    .playback
                    .duration_since(&ts.callback)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                if let Ok(mut c) = shared.clock.try_lock() {
                    *c = ClockSnap { pos, at: Instant::now(), latency, playing };
                }

                for frame in data.chunks_exact_mut(channels) {
                    let (l, r) = if playing {
                        let i = pos.floor();
                        let t = pos - i;
                        let s = match &sinc {
                            Some(k) if t != 0.0 || step != 1.0 => k.at(&track, i as i64, t),
                            _ => track.frame(i as i64),
                        };
                        pos += step;
                        s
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

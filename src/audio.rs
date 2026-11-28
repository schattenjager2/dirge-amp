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
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("unsupported format: {e}"))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or("no audio track")?
        .clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("unsupported codec: {e}"))?;
    let sample_rate = track.codec_params.sample_rate.ok_or("unknown sample rate")?;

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
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt frame
            Err(e) => return Err(format!("decode: {e}")),
        };
        let spec = *decoded.spec();
        let ch = spec.channels.count();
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
    Ok(Track { name, sample_rate, samples: out })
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
                    "note: device refused {} Hz ({e}); playing at {} Hz with linear resampling",
                    track.sample_rate, cfg.sample_rate.0
                );
                (build(&device, &cfg, track.clone(), shared.clone())?, cfg.sample_rate.0)
            }
        };
        stream.play().map_err(|e| e.to_string())?;
        if device_rate != track.sample_rate {
            eprintln!("output: {device_rate} Hz (resampled)");
        }
        Ok(Self { track, shared, _stream: stream })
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
    // File frames to advance per device frame (1.0 when rates match = no interpolation).
    let step = track.sample_rate as f64 / cfg.sample_rate.0 as f64;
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
                        let t = (pos - i) as f32;
                        let (l0, r0) = track.frame(i as i64);
                        let s = if t == 0.0 {
                            (l0, r0)
                        } else {
                            let (l1, r1) = track.frame(i as i64 + 1);
                            (l0 + (l1 - l0) * t, r0 + (r1 - r0) * t)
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

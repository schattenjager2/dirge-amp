mod aiff;
mod analysis;
mod art;
mod aspect;
mod lame;
mod lamp;
mod survey;
mod sysinfo;
mod syspane;
mod hist;
mod card;
mod labels;
mod meters;
mod remote;
mod controller;
mod audio;
mod render;
mod resample;
mod resample_test;
mod rta;
mod scope;
mod settings;
mod shortlist;
mod spectrogram;
mod strip;
mod tempo;
mod varispeed_test;
mod text;
mod theme;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId, WindowLevel};

use analysis::Spectrum;
use audio::{Advance, Player, Track};
use analysis::Frames;
use meters::{FileLoudness, Meters};
use render::{BarsView, CardView, MeterView, OverviewView, SpectrogramView};
use rta::{Resolution, Response, Rta};
use spectrogram::Spectrogram;
use render::{FrameParams, LayoutMode, LeftPanel, Renderer, RightPanel, Segment};
use scope::{Acquisition, Band, Lanes, Scope, ScopeParams, Trigger};
use theme::Theme;

const HELP: &str = "\
dirge-amp — drop a WAV / AIFF / FLAC / ALAC / MP3 onto the window (or pass a path)

  space        play / pause; hold for the tape (↑↓ cue, release to drop the needle, esc cancels)
               left/right   jog 5 s along the tape, across splices (shift: 30 s);
                            hold: cue / review, heard at up to 8x (shift: fast wind, silent)
  home         back to start         tab          layout: both / left / right
  delete       eject: the tape comes out, the deck stands empty (its memory let go)
  q / Q        back to the mark / mark this place (one mark, anywhere on the tape)
  l            left panel: goniometer / polar / phase portrait / sample histogram / cycle return map / album art
  d            phase portrait delay 0.5 / 1 / 2 / 5 / 10 ms; histogram window 0.5 / 2 / 10 s / whole file
  s            histogram scale: linear / log (dBFS)
  w            right panel: spectrum / waveform scope / spectrogram / bars (RTA)
  b            scope timebase 5 / 10 / 20 / 50 / 100 ms; spectrogram span 5 / 10 / 20 / 60 s
  r            scope trigger: free-run / triggered / triggered on the low band
               bars: b = ⅓ octave / octave bands, r = fast / slow response
  a / A        acquisition: sample / average / envelope; A: depth 4-256 sweeps
  m            scope lanes: L/R or mid/side
  e            scope band: full / low / mid / high / stack (crossover 246 / 2484 Hz)
  c            scope CRT phosphor (beam + persistence)
  h            theme: Ice / P31 / P7 / Stereo Pair / Sodium / Plotter / Bitmap
  v            meter strip on/off
  n / N        overview: dot matrix / waveform / frequency bands / off; N: span 15 s / 30 s / 1 min / 2 min
  mouse        hold the overview strip: hand on the record (drag to scratch / scrub; throw it and it coasts)
               double-click the overview: drop the needle there (past a splice: on that track)
               wheel over the overview: jog 1 s of tape a notch (down: forward, up: back)
               right-click the overview: its span, as N
  , . < > / ;  varispeed -/+0.1%, -/+1% (within ±8%); / reverse; ; back to 1x
  '            platter: normal / 45 played at 33 (-25.9%) / half speed (the pitch works around it)
  j            file card on/off (format, rate, channels, output, tempo, time)
  x            metronome: a ball meeting a wall on every measured beat; blurs where the beat is unclear (on/off)
  k            keep: add / remove the track on today's shortlist (~/Music/Shortlists/DATE.m3u8)
  up/down      beam brightness       z            zoom 1x / 2x / 4x (both scopes)
  p            persistence           t            spectrum tilt 0 / 3 / 4.5 dB/oct
  o            smoothing off / 1/24 / 1/12 / 1/6 octave
  g            grid on/off           f            fullscreen
  F            pop out: small window on top in the corner (drag to move, edges to resize); again to return
  C            compact: overview, one instrument (w: bars / waveform) and the folded card, for a small window
  u / U        listening level: raw / tape matched to -18 LUFS (never past -1 dBTP); U: dim -20 dB
  y            output: stereo / mono (both speakers (L + R) / 2: a mono PA, one speaker)
  [ / ]        visual sync -/+ 5 ms  esc          quit
  i            show / hide on-screen help
  I            sys-info: memory, the track's file, the audio path, frame timing, GPU, build
";

const UPSAMPLE: f64 = 4.0;
const PERSISTENCE: [f32; 4] = [0.015, 0.035, 0.100, 0.300];
const ZOOM: [f32; 3] = [1.0, 2.0, 4.0];
const TIMEBASE_MS: [f64; 5] = [5.0, 10.0, 20.0, 50.0, 100.0];
const DEPTH: [u32; 4] = [4, 16, 64, 256];
const SPAN_S: [f64; 4] = [5.0, 10.0, 20.0, 60.0];
const OVERVIEW_S: [f64; 4] = [15.0, 30.0, 60.0, 120.0];
/// The band split goes to the overview in pieces this often (s) as it's
/// made, so the lanes and the waveform print in.
const PRINT_S: f64 = 0.1;
/// The waveform's colour compares the bands against music's usual balance,
/// not a flat one: music falls 4.5 dB an octave (the spectrum's default
/// tilt), 1.5 dB an octave once in octave-wide bands (which take in 3 dB
/// an octave more as they go up). Each band is raised by that slope from
/// the low band's centre to its own, so a column with music's usual
/// balance mixes to neutral and leans to a band only where it's louder
/// than music usually is there.
const WAVE_SLOPE_DB_OCT: f32 = 1.5;

/// The bands' weights (amplitude) for the waveform's colour, for this
/// crossover (bands from 20 Hz to 20 kHz; centres geometric).
fn band_weights(xo: analysis::Crossover) -> [f32; 3] {
    let centre = |a: f32, b: f32| (a * b).sqrt();
    let c = [centre(20.0, xo.low_hz), centre(xo.low_hz, xo.high_hz), centre(xo.high_hz, 20000.0)];
    c.map(|f| 10f32.powf(WAVE_SLOPE_DB_OCT * (f / c[0]).log2() / 20.0))
}

/// The waveform's timing marks for each span (s): a short tick every
/// first, a long one every second, counted from each track's start.
const WAVE_TICK_S: [[f32; 2]; 4] = [[1.0, 10.0], [1.0, 10.0], [2.0, 10.0], [5.0, 30.0]];
/// The overview's columns never get finer than this many of the
/// analysis's blocks (meters::BLOCK_SECS) each: finer, neighbouring columns
/// would hold one block or two by the arithmetic, a texture that isn't the
/// music's. (It binds the band lanes at 15 s: fewer, wider columns.)
const OV_MIN_BLOCKS: f64 = 3.0;

/// Top-margin overview: the dot-matrix level display, the waveform (band
/// coloured), the analytical three-band lanes, or nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverviewMode {
    Dots,
    Wave,
    Bands,
    Off,
}

impl OverviewMode {
    fn next(self) -> Self {
        match self {
            OverviewMode::Dots => OverviewMode::Wave,
            OverviewMode::Wave => OverviewMode::Bands,
            OverviewMode::Bands => OverviewMode::Off,
            OverviewMode::Off => OverviewMode::Dots,
        }
    }

    fn key(self) -> &'static str {
        match self {
            OverviewMode::Dots => "dots",
            OverviewMode::Wave => "wave",
            OverviewMode::Bands => "bands",
            OverviewMode::Off => "off",
        }
    }

    /// Settings value; "on" is the old on/off form.
    fn parse(v: &str) -> Self {
        match v {
            "wave" => OverviewMode::Wave,
            "bands" => OverviewMode::Bands,
            "off" => OverviewMode::Off,
            _ => OverviewMode::Dots,
        }
    }
}
/// Spectrogram time grid step for each span.
const SPAN_GRID_S: [f64; 4] = [0.5, 1.0, 2.0, 5.0];
const DELAY_MS: [f64; 5] = [0.5, 1.0, 2.0, 5.0, 10.0];
/// Histogram windows (s); one more step past the end = the whole file.
const HIST_WINDOW_S: [f64; 3] = [0.5, 2.0, 10.0];
/// Polar mode draws dots rather than a connected path; this brings their
/// brightness in line with the line-drawn modes.
const POLAR_DOT_ENERGY: f32 = 5.0;
/// Return map: beam energy per plotted cycle.
const CYCLE_DOT_ENERGY: f32 = 1.5;

/// Zero-crossing state for the cycle return map.
#[derive(Default)]
struct Cycles {
    /// Next frame to examine, and the signal at the frame before it.
    next: Option<i64>,
    prev: f32,
    /// Time of the last rising crossing (frames, sub-sample) and the length
    /// of the cycle that ended there.
    last_t: Option<f64>,
    last_period: Option<f64>,
    /// L / R energy over the current cycle (for its stereo position).
    el: f64,
    er: f64,
}
const TILT: [f32; 3] = [0.0, 3.0, 4.5];
const SMOOTHING: [f32; 4] = [0.0, 1.0 / 24.0, 1.0 / 12.0, 1.0 / 6.0];
const SMOOTHING_NAME: [&str; 4] = ["off", "1/24", "1/12", "1/6"];

/// Beam brightness is the scopes' exposure (the light gathered, times
/// this), set in thirds of a stop either side of the default, as on a
/// camera: three presses double it. From -6 to +4 stops.
const EXPOSURE: f32 = 10.0;
const BRIGHT_LOW: i32 = -18;
const BRIGHT_HIGH: i32 = 12;

/// The exposure `thirds` of a stop from the default.
fn exposure_of(thirds: i32) -> f32 {
    EXPOSURE * 2f32.powf(thirds as f32 / 3.0)
}

/// `thirds` of a stop, as shown: "0 stops", "+⅓ stop", "−1 stop", "+1⅔ stops".
fn stops_text(thirds: i32) -> String {
    if thirds == 0 {
        return "0 stops".into();
    }
    let sign = if thirds > 0 { "+" } else { "\u{2212}" };
    let (whole, part) = (thirds.abs() / 3, thirds.abs() % 3);
    let frac = ["", "\u{2153}", "\u{2154}"][part as usize];
    let unit = if thirds.abs() <= 3 { "stop" } else { "stops" };
    if whole == 0 { format!("{sign}{frac} {unit}") } else { format!("{sign}{whole}{frac} {unit}") }
}

#[derive(Clone)]
struct Knobs {
    /// Beam brightness, in thirds of a stop from the default (exposure_of).
    bright: i32,
    persistence: usize,
    zoom: usize,
    tilt: usize,
    smoothing: usize,
    grid: bool,
    layout: LayoutMode,
    left: LeftPanel,
    delay: usize,
    right: RightPanel,
    timebase: usize,
    span: usize,
    trigger: Trigger,
    acquisition: Acquisition,
    depth: usize,
    lanes: Lanes,
    band: Band,
    /// Crossover frequencies for band focus (Mixxx's default EQ split).
    band_low_hz: f32,
    band_high_hz: f32,
    phosphor: bool,
    theme: Theme,
    meters: bool,
    overview: OverviewMode,
    overview_span: usize,
    /// The file card in the bottom-right margin.
    card: bool,
    metronome: bool,
    /// Bars (RTA): band resolution and time weighting.
    bars_res: Resolution,
    bars_response: Response,
    /// Histogram: window index (HIST_WINDOW_S.len() = whole file) and scale.
    hist_window: usize,
    hist_scale: hist::Scale,
    sync_ms: f64,
    help: bool,
    /// Compact mode (`C`): the overview, one instrument and the folded card,
    /// for a small window; the instrument is bars or, with `compact_wave`,
    /// the waveform.
    compact: bool,
    compact_wave: bool,
    /// Listening level (`u`): level matching on (the tape brought to
    /// LEVEL_TARGET_LUFS) or raw (the file's own level).
    level_match: bool,
}

fn pick<T: Copy + std::fmt::Debug>(all: &[T], name: &str) -> Option<T> {
    all.iter().copied().find(|v| format!("{v:?}").eq_ignore_ascii_case(name))
}

fn index_of<T: Copy + Into<f64>>(list: &[T], v: &str) -> Option<usize> {
    let v: f64 = v.parse().ok()?;
    list.iter().position(|x| ((*x).into() - v).abs() < 1e-6)
}

impl Default for Knobs {
    fn default() -> Self {
        Knobs {
            bright: 0,
            persistence: 1,
            zoom: 0,
            tilt: 2,
            smoothing: 0,
            grid: true,
            layout: LayoutMode::Both,
            left: LeftPanel::Goniometer,
            delay: 2,
            right: RightPanel::Scope,
            timebase: 2,
            span: 1,
            trigger: Trigger::Low,
            acquisition: Acquisition::Sample,
            depth: 1,
            lanes: Lanes::LeftRight,
            band: Band::Full,
            band_low_hz: 246.0,
            band_high_hz: 2484.0,
            phosphor: false,
            theme: Theme::Ice,
            meters: true,
            overview: OverviewMode::Dots,
            overview_span: 1,
            card: true,
            metronome: false,
            bars_res: Resolution::Third,
            bars_response: Response::Fast,
            hist_window: 1,
            hist_scale: hist::Scale::Linear,
            sync_ms: 0.0,
            help: false,
            compact: false,
            compact_wave: false,
            level_match: false,
        }
    }
}

impl Knobs {
    /// The settings as the frame uses them. In compact mode a small deck:
    /// overview (never off), one instrument (the bars, as set for the full
    /// layout, or a triggered one-lane waveform at 20 ms), the card; no
    /// meter strip, metronome or left panel. Nothing here is saved: the full
    /// layout's settings stay as they were.
    fn view(&self) -> Self {
        let mut k = self.clone();
        if k.compact {
            k.layout = LayoutMode::Right;
            k.meters = false;
            k.metronome = false;
            k.card = true;
            if k.overview == OverviewMode::Off {
                k.overview = OverviewMode::Dots;
            }
            if k.compact_wave {
                k.right = RightPanel::Scope;
                k.timebase = 2;
                // (Always triggered here; on the low band if that's chosen.)
                if k.trigger == Trigger::Free {
                    k.trigger = Trigger::Trace;
                }
                k.band = Band::Full;
                k.acquisition = Acquisition::Sample;
                k.lanes = Lanes::Mono;
                k.zoom = 0;
            } else {
                k.right = RightPanel::Bars;
            }
        }
        k
    }

    fn crossover(&self) -> analysis::Crossover {
        analysis::Crossover {
            low_hz: self.band_low_hz.min(self.band_high_hz),
            high_hz: self.band_high_hz.max(self.band_low_hz),
        }
    }

    /// Settings file contents (see settings.rs). The help overlay isn't saved.
    fn to_text(&self) -> String {
        let on = |b: bool| if b { "on" } else { "off" };
        [
            format!("theme {:?}", self.theme),
            format!("layout {:?}", self.layout),
            format!("left {:?}", self.left),
            format!("delay_ms {}", DELAY_MS[self.delay]),
            format!("right {:?}", self.right),
            format!("lanes {:?}", self.lanes),
            format!("band {:?}", self.band),
            format!("band_low_hz {}", self.band_low_hz),
            format!("band_high_hz {}", self.band_high_hz),
            format!("acquisition {:?}", self.acquisition),
            format!("depth {}", DEPTH[self.depth]),
            format!("timebase_ms {}", TIMEBASE_MS[self.timebase]),
            format!("span_s {}", SPAN_S[self.span]),
            format!("trigger {}", match self.trigger {
                Trigger::Free => "off",
                Trigger::Trace => "on",
                Trigger::Low => "low",
            }),
            format!("phosphor {}", on(self.phosphor)),
            format!("persistence_ms {}", (PERSISTENCE[self.persistence] * 1000.0).round()),
            format!("zoom {}", ZOOM[self.zoom]),
            format!("brightness_thirds {}", self.bright),
            format!("tilt {}", TILT[self.tilt]),
            format!("smoothing {}", SMOOTHING_NAME[self.smoothing]),
            format!("grid {}", on(self.grid)),
            format!("meters {}", on(self.meters)),
            format!("overview {}", self.overview.key()),
            format!("overview_span_s {}", OVERVIEW_S[self.overview_span]),
            format!("card {}", on(self.card)),
            format!("metronome {}", on(self.metronome)),
            format!("bars_bands {:?}", self.bars_res),
            format!("bars_response {:?}", self.bars_response),
            format!(
                "hist_window {}",
                HIST_WINDOW_S.get(self.hist_window).map_or("file".to_string(), |w| w.to_string())
            ),
            format!("hist_scale {:?}", self.hist_scale),
            format!("sync_ms {}", self.sync_ms),
            format!("compact {}", on(self.compact)),
            format!("compact_instrument {}", if self.compact_wave { "waveform" } else { "bars" }),
            format!("level {}", if self.level_match { "match" } else { "raw" }),
        ]
        .join("\n")
            + "\n"
    }

    fn apply(&mut self, key: &str, v: &str) {
        let flag = |v: &str| v == "on";
        match key {
            "theme" => self.theme = pick(&theme::ALL, &v.replace(' ', "")).unwrap_or(self.theme),
            "layout" => {
                self.layout = pick(&[LayoutMode::Both, LayoutMode::Gonio, LayoutMode::Right], v)
                    .unwrap_or(self.layout)
            }
            "left" => self.left = pick(&LeftPanel::ALL, v).unwrap_or(self.left),
            "delay_ms" => self.delay = index_of(&DELAY_MS, v).unwrap_or(self.delay),
            "right" => {
                self.right = pick(&RightPanel::ALL, v).unwrap_or(self.right)
            }
            "lanes" => self.lanes = pick(&[Lanes::LeftRight, Lanes::MidSide], v).unwrap_or(self.lanes),
            "band" => self.band = pick(&Band::ALL, v).unwrap_or(self.band),
            "band_low_hz" | "band_high_hz" => {
                if let Ok(x) = v.parse::<f32>() {
                    if x.is_finite() && (20.0..=20000.0).contains(&x) {
                        if key == "band_low_hz" {
                            self.band_low_hz = x;
                        } else {
                            self.band_high_hz = x;
                        }
                    }
                }
            }
            "acquisition" => {
                self.acquisition =
                    pick(&[Acquisition::Sample, Acquisition::Average, Acquisition::Envelope], v)
                        .unwrap_or(self.acquisition)
            }
            "depth" => self.depth = index_of(&DEPTH, v).unwrap_or(self.depth),
            "timebase_ms" => self.timebase = index_of(&TIMEBASE_MS, v).unwrap_or(self.timebase),
            "span_s" => self.span = index_of(&SPAN_S, v).unwrap_or(self.span),
            "trigger" => {
                self.trigger = match v {
                    "on" => Trigger::Trace,
                    "low" => Trigger::Low,
                    _ => Trigger::Free,
                }
            }
            "phosphor" => self.phosphor = flag(v),
            "persistence_ms" => {
                let ms: Vec<f32> = PERSISTENCE.iter().map(|p| (p * 1000.0).round()).collect();
                self.persistence = index_of(&ms, v).unwrap_or(self.persistence)
            }
            "zoom" => self.zoom = index_of(&ZOOM, v).unwrap_or(self.zoom),
            "brightness_thirds" => {
                if let Ok(t) = v.parse::<i32>() {
                    self.bright = t.clamp(BRIGHT_LOW, BRIGHT_HIGH);
                }
            }
            // (Saved before the steps were stops: the exposure itself, to
            // the nearest third of a stop.)
            "brightness" => {
                if let Ok(x) = v.parse::<f32>() {
                    if x.is_finite() && x > 0.0 {
                        self.bright = ((3.0 * (x / EXPOSURE).log2()).round() as i32).clamp(BRIGHT_LOW, BRIGHT_HIGH);
                    }
                }
            }
            "tilt" => self.tilt = index_of(&TILT, v).unwrap_or(self.tilt),
            "smoothing" => {
                self.smoothing = SMOOTHING_NAME.iter().position(|n| *n == v).unwrap_or(self.smoothing)
            }
            "grid" => self.grid = flag(v),
            "meters" => self.meters = flag(v),
            "overview" => self.overview = OverviewMode::parse(v),
            "card" => self.card = flag(v),
            "metronome" => self.metronome = flag(v),
            "hist_window" => {
                self.hist_window = if v == "file" {
                    HIST_WINDOW_S.len()
                } else {
                    index_of(&HIST_WINDOW_S, v).unwrap_or(self.hist_window)
                }
            }
            "hist_scale" => self.hist_scale = pick(&hist::Scale::ALL, v).unwrap_or(self.hist_scale),
            "bars_bands" => self.bars_res = pick(&Resolution::ALL, v).unwrap_or(self.bars_res),
            "bars_response" => self.bars_response = pick(&Response::ALL, v).unwrap_or(self.bars_response),
            "overview_span_s" => self.overview_span = index_of(&OVERVIEW_S, v).unwrap_or(self.overview_span),
            "sync_ms" => self.sync_ms = v.parse().unwrap_or(self.sync_ms),
            "compact" => self.compact = flag(v),
            "compact_instrument" => self.compact_wave = v == "waveform",
            "level" => self.level_match = v == "match",
            _ => {}
        }
    }
}

/// A track decoding and being analyzed in the background, with its results
/// as they arrive.
struct Prep {
    /// Position on the tape.
    index: usize,
    name: String,
    track_rx: Receiver<Result<Arc<Track>, String>>,
    loud_rx: Receiver<FileLoudness>,
    tempo_rx: Receiver<TempoResult>,
    /// Album art, looked for alongside (Some(None): there's none).
    art_rx: Receiver<Option<Arc<art::Art>>>,
    track: Option<Arc<Track>>,
    loud: Option<Arc<FileLoudness>>,
    tempo: Option<TempoResult>,
    art: Option<Option<Arc<art::Art>>>,
    failed: bool,
    /// Why it failed (the decoder's word), for the card.
    error: Option<String>,
    /// Whether the player took it for a gapless handoff (None: not offered).
    queued: Option<bool>,
}

impl Prep {
    /// Decode and measure track `index` of the tape. With the tape's survey:
    /// a track it hasn't taken yet is claimed, and its measurements handed
    /// in; one it's measured already isn't measured again.
    fn spawn(index: usize, path: &std::path::Path, xo: analysis::Crossover, survey: Option<&survey::Survey>) -> Self {
        let sink = survey.and_then(|s| s.claim(index));
        let known = survey.and_then(|s| s.measured(index, xo));
        let path = path.to_path_buf();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (tx, track_rx) = channel();
        let (ltx, loud_rx) = channel();
        let (ttx, tempo_rx) = channel();
        let (atx, art_rx) = channel();
        // Album art in its own thread: it doesn't wait for the audio.
        let art_path = path.clone();
        std::thread::spawn(move || {
            let _ = atx.send(art::find(&art_path).map(Arc::new));
        });
        std::thread::spawn(move || match audio::decode(&path) {
            Ok(track) => {
                let track = Arc::new(track);
                let _ = tx.send(Ok(track.clone()));
                // Tempo in its own thread, alongside the loudness pass.
                let tt = track.clone();
                std::thread::spawn(move || {
                    let t = Instant::now();
                    let o = tempo::onsets(&tt);
                    let result = match tempo::analyze(&o) {
                        Some(a) => {
                            let r = tempo::reading(&a);
                            let m = tempo::beat_map(&o, &a, &r);
                            (r, m)
                        }
                        None => (tempo::Reading::None, None),
                    };
                    eprintln!("tempo analysis: {:.1} s, {}", t.elapsed().as_secs_f32(), result.0.text());
                    let _ = ttx.send(result);
                });
                let t = Instant::now();
                let (frames, rate) = (track.frames() as u64, track.sample_rate);
                let mut loud = if let Some(known) = known {
                    // The survey's measured it: all but the histograms.
                    (*known).clone()
                } else {
                    // In stages, each sent as it's done, so the overview's
                    // dots don't wait for the band split or the histograms.
                    let mut loud = FileLoudness::analyze(&track);
                    let _ = ltx.send(loud.clone());
                    if let Some(s) = &sink {
                        s.ready(frames, rate, Arc::new(loud.clone()));
                    }
                    // The band split (the lanes', the waveform's) as it goes,
                    // a piece every PRINT_S, so they print in from the file's
                    // start rather than all at once after a wait.
                    let mut sent = Instant::now();
                    loud.compute_bands(&track, xo, |l| {
                        if sent.elapsed().as_secs_f64() >= PRINT_S {
                            let _ = ltx.send(l.clone());
                            sent = Instant::now();
                        }
                    });
                    if let Some(s) = &sink {
                        s.ready(frames, rate, Arc::new(loud.clone()));
                    }
                    loud
                };
                let _ = ltx.send(loud.clone());
                loud.hist = Some([
                    hist::Histogram::of_track(&track, hist::Scale::Linear),
                    hist::Histogram::of_track(&track, hist::Scale::Log),
                ]);
                eprintln!("loudness analysis: {:.1} s", t.elapsed().as_secs_f32());
                let _ = ltx.send(loud);
            }
            Err(e) => {
                if let Some(s) = &sink {
                    s.failed();
                }
                let _ = tx.send(Err(e));
            }
        });
        Self {
            index,
            name,
            track_rx,
            loud_rx,
            tempo_rx,
            art_rx,
            track: None,
            loud: None,
            tempo: None,
            art: None,
            failed: false,
            error: None,
            queued: None,
        }
    }

    fn poll(&mut self) {
        if self.track.is_none() && !self.failed {
            match self.track_rx.try_recv() {
                Ok(Ok(t)) => self.track = Some(t),
                Ok(Err(e)) => {
                    eprintln!("could not load {}: {e}", self.name);
                    self.error = Some(e.to_string());
                    self.failed = true;
                }
                Err(_) => {}
            }
        }
        // The latest stage of the analysis (see FileLoudness::complete).
        while let Ok(l) = self.loud_rx.try_recv() {
            self.loud = Some(Arc::new(l));
        }
        if self.tempo.is_none() {
            self.tempo = self.tempo_rx.try_recv().ok();
        }
        if self.art.is_none() {
            self.art = self.art_rx.try_recv().ok();
        }
    }
}

/// A file's tempo reading and the beat grid behind it.
type TempoResult = (tempo::Reading, Option<tempo::BeatMap>);

/// Metronome display: a single row of dots, a wall at each end.
/// Hand freed heap memory back to the system (glibc keeps some for reuse
/// otherwise): after an eject, so a deck standing empty holds little.
fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// The cold deck's silence: an empty track, heard at this rate.
const COLD_RATE: f64 = 48000.0;
static COLD_TRACK: std::sync::LazyLock<Track> =
    std::sync::LazyLock::new(|| Track { name: String::new(), sample_rate: COLD_RATE as u32, samples: Vec::new(), info: Default::default() });
const METRO_COLS: usize = 41;
/// The metronome with no tape: every lamp dark.
const METRO_COLD: [[f32; 4]; METRO_COLS] = [[0.0; 4]; METRO_COLS];
/// How long the ball's trail and a wall's flash take to fade (s).
const METRO_TRAIL_S: f32 = 0.07;
const METRO_FLASH_S: f32 = 0.16;
/// The ball's spread (Gaussian sigma, in dots) at full focus and at none.
const METRO_SIGMA: (f32, f32) = (0.3, 3.8);

/// The platter's speed, under the pitch setting: the file as it is, a 45
/// played at 33 (33⅓ / 45 = 20/27, the New Beat move), or half speed (an
/// octave down). The pitch keys work around whichever is set, as a
/// turntable's fader does around its 33 or 45. Exact ratios, so each
/// stands still on its own strobe row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Platter {
    #[default]
    Normal,
    FortyFiveAt33,
    Half,
}

impl Platter {
    fn ratio(self) -> f64 {
        match self {
            Platter::Normal => 1.0,
            Platter::FortyFiveAt33 => 20.0 / 27.0,
            Platter::Half => 0.5,
        }
    }

    fn next(self) -> Self {
        match self {
            Platter::Normal => Platter::FortyFiveAt33,
            Platter::FortyFiveAt33 => Platter::Half,
            Platter::Half => Platter::Normal,
        }
    }

    /// On the card's OUTPUT line (None at normal speed).
    fn name(self) -> Option<&'static str> {
        match self {
            Platter::Normal => None,
            Platter::FortyFiveAt33 => Some("45 at 33"),
            Platter::Half => Some("half speed"),
        }
    }

    /// Before the pitch readout by the strobe (None at normal speed).
    fn mark(self) -> Option<&'static str> {
        match self {
            Platter::Normal => None,
            Platter::FortyFiveAt33 => Some("45\u{2192}33"),
            Platter::Half => Some("\u{00bd}"),
        }
    }
}

/// The strobe window: a turntable's speed check. The platter's edge carries
/// a bright and a dim dot per 1/120 s of tape at 1x, under a lamp that
/// flashes 120 times a second (a neon lamp on 60 Hz mains). At exactly 1x
/// the pairs move one pair between flashes and stand still; off speed they
/// drift, 120 pairs/s per unit of speed off (+1%: 2.4 dots/s, +0.1%: one
/// dot every 4 s), and under a hand or the motor's ramps they shimmer and
/// jump, as a real strobe does. Paused (or at exactly -1x) they stand
/// still, as they do.
#[derive(Default)]
struct Strobe {
    /// The last frame: when (s since `start`) and the tape's position then
    /// (s of tape).
    start: Option<Instant>,
    last: Option<(f64, f64)>,
    /// Where the dot pairs stood (in pairs, 0-1) at each flash in the last
    /// frame that had one.
    phases: Vec<f32>,
    /// The row being read (the platter's ratio; 0 before the first frame).
    row: f64,
}

const STROBE_HZ: f64 = 120.0;

impl Strobe {
    /// Bring the strobe up to `now`, the tape at `pos` s (None: no tape),
    /// read on the row for a platter at `row` x (see Platter): its dots
    /// are 1/row as far apart in tape, so they stand still at exactly that
    /// speed. A change of row is a change of where you look, not a jump of
    /// the platter: it starts afresh.
    fn update(&mut self, now: Instant, pos: Option<f64>, row: f64) {
        let start = *self.start.get_or_insert(now);
        let t = now.duration_since(start).as_secs_f64();
        if row != self.row {
            self.row = row;
            self.last = None;
            self.phases.clear();
        }
        let Some(pos) = pos.map(|p| p / row) else {
            self.last = None;
            return;
        };
        if let Some((t0, p0)) = self.last.filter(|&(t0, _)| t > t0) {
            // Flashes since the last frame, the tape between the two
            // frames' positions (the newest few).
            let (first, last) = ((t0 * STROBE_HZ).floor() as i64 + 1, (t * STROBE_HZ).floor() as i64);
            if last >= first {
                let from = first.max(last - render::STROBE_FLASHES as i64 + 1);
                self.phases = (from..=last)
                    .map(|n| {
                        let tf = n as f64 / STROBE_HZ;
                        let pf = p0 + (pos - p0) * (tf - t0) / (t - t0);
                        (pf * STROBE_HZ).rem_euclid(1.0) as f32
                    })
                    .collect();
            }
        } else if self.phases.is_empty() {
            self.phases = vec![(pos * STROBE_HZ).rem_euclid(1.0) as f32];
        }
        self.last = Some((t, pos));
    }
}

/// The metronome ball: it travels wall to wall in exactly one measured
/// beat, so it meets a wall on every beat of the grid behind the TEMPO
/// reading (and with it the file's kicks, if the reading is right). Where
/// the local analysis hears no clear pulse at that tempo, the ball spreads
/// out and dims, like an error bar; it tightens to one dot as the pulse
/// comes into focus. It lies still in the middle when there's no reading.
#[derive(Default)]
struct Metro {
    /// Per column: (ball brightness, wall flash, resting, has data).
    cols: Vec<[f32; 4]>,
    /// Beat count last frame.
    last: Option<f64>,
}

impl Metro {
    /// Ball position (0 = left wall, 1 = right wall) at beat count `b`:
    /// left on even beats, right on odd ones, constant speed between.
    fn x(b: f64) -> f64 {
        let k = b.floor();
        let f = b - k;
        if (k as i64).rem_euclid(2) == 0 { f } else { 1.0 - f }
    }

    /// `beat`: (beat count, focus 0..1).
    fn update(&mut self, beat: Option<(f64, f32)>, dt: f32) {
        let n = METRO_COLS;
        if self.cols.len() != n {
            self.cols = vec![[0.0, 0.0, 0.0, 1.0]; n];
        }
        let (trail, flash) = ((-dt / METRO_TRAIL_S).exp(), (-dt / METRO_FLASH_S).exp());
        for c in &mut self.cols {
            c[0] *= trail;
            c[1] *= flash;
            c[2] = 0.0;
        }
        let Some((b, focus)) = beat else {
            self.cols[n / 2][2] = 1.0;
            self.last = None;
            return;
        };
        let f = focus.clamp(0.0, 1.0);
        let blur = 1.0 - f;
        let sigma = METRO_SIGMA.0 + (METRO_SIGMA.1 - METRO_SIGMA.0) * blur * blur;
        let peak = 0.4 + 0.6 * f;
        let span = (n - 1) as f64;
        // Light the ball at beat count `b`: snapped to a dot when in focus,
        // a soft spread around its true position when not.
        let light = |cols: &mut [[f32; 4]], b: f64| {
            let x = Self::x(b) * span;
            let c = (x.round() + (x - x.round()) * blur as f64) as f32;
            let reach = (sigma * 3.0).ceil() as i32;
            for i in (c.round() as i32 - reach)..=(c.round() as i32 + reach) {
                if i < 0 || i >= n as i32 {
                    continue;
                }
                let d = (i as f32 - c) / sigma;
                let v = peak * (-0.5 * d * d).exp();
                let cell = &mut cols[i as usize][0];
                *cell = cell.max(v);
            }
        };
        match self.last.filter(|l| (b - l).abs() < 2.0) {
            Some(l) => {
                // Sweep the path since last frame so a fast ball leaves an
                // unbroken trail; flash each wall it reached, as sure of
                // the hit as the analysis is of the beat.
                let steps = (((b - l).abs() * n as f64 * 2.0).ceil() as usize).max(1);
                for i in 1..=steps {
                    light(&mut self.cols, l + (b - l) * i as f64 / steps as f64);
                }
                let (lo, hi) = (l.min(b), l.max(b));
                let mut k = lo.floor() + 1.0;
                while k <= hi {
                    let w = if (k as i64).rem_euclid(2) == 0 { 0 } else { n - 1 };
                    let c = &mut self.cols[w][1];
                    *c = c.max(0.25 + 0.75 * f);
                    k += 1.0;
                }
            }
            None => light(&mut self.cols, b),
        }
        self.last = Some(b);
    }
}

/// How much of the tape has played (0-1), by time: the tracks before
/// `pos_in` plus `secs` into it, over the whole tape (`lens`: each track's
/// length). None if any track's length is unknown: the take-up reel isn't
/// guessed. A lone file (no tape) is its own tape.
fn tape_played(lens: &[Option<f64>], pos_in: usize, secs: f64, track_secs: f64) -> Option<f32> {
    if lens.is_empty() {
        return (track_secs > 0.0).then(|| (secs / track_secs).clamp(0.0, 1.0) as f32);
    }
    let lens: Vec<f64> = lens.iter().map(|l| l.filter(|&s| s > 0.0)).collect::<Option<_>>()?;
    let total: f64 = lens.iter().sum();
    let before: f64 = lens[..pos_in.min(lens.len())].iter().sum();
    let here = lens.get(pos_in).map_or(0.0, |&l| secs.min(l));
    Some(((before + here) / total).clamp(0.0, 1.0) as f32)
}

/// The tape as the overview lays it out: the playing track and where it
/// starts (s), and each track whose place is known: (tape index, start
/// (s), length (frames, rate) if known). Tape time 0 is the anchor track's
/// start.
struct OvTape {
    cur: usize,
    start: f64,
    tracks: Vec<(usize, f64, Option<(u64, u32)>)>,
}

/// Where the playing track `cur` starts on the overview's tape time: 0 at
/// `anchor`'s start, with every length between known (`len`: frames,
/// rate); otherwise the playing track becomes the anchor. Returns (anchor,
/// start in s).
fn tape_anchor(cur: usize, anchor: Option<usize>, len: &dyn Fn(usize) -> Option<(u64, u32)>) -> (usize, f64) {
    let a = anchor.unwrap_or(cur);
    let secs = |i: usize| len(i).map(|(f, r)| f as f64 / r as f64);
    let start = if a <= cur {
        (a..cur).map(secs).sum::<Option<f64>>()
    } else {
        (cur..a).map(secs).sum::<Option<f64>>().map(|s| -s)
    };
    match start {
        Some(s) => (a, s),
        None => (cur, 0.0),
    }
}

/// The tracks of an `n`-track tape that reach into tape time [`lo`, `hi`]
/// (s), around `cur` starting at `start`: as far each way as the lengths
/// are known. The first unknown one ahead is included (its start, a
/// splice, is known).
fn tape_around(
    cur: usize,
    start: f64,
    n: usize,
    len: &dyn Fn(usize) -> Option<(u64, u32)>,
    lo: f64,
    hi: f64,
) -> Vec<(usize, f64, Option<(u64, u32)>)> {
    let secs = |l: (u64, u32)| l.0 as f64 / l.1 as f64;
    let mut out = vec![(cur, start, len(cur))];
    // Behind.
    let mut s = start;
    for j in (0..cur).rev() {
        let Some(l) = len(j) else { break };
        s -= secs(l);
        if s + secs(l) < lo {
            break;
        }
        out.insert(0, (j, s, Some(l)));
    }
    // Ahead.
    let mut s = start;
    let mut l = len(cur);
    for j in cur + 1..n {
        let Some(prev) = l else { break };
        s += secs(prev);
        if s > hi {
            break;
        }
        l = len(j);
        out.push((j, s, l));
    }
    out
}

/// A hand on the record (mouse held on the overview strip).
struct Grab {
    /// Window x (physical px) where the hand went down, and the record
    /// position then.
    x0: f32,
    pos0: f64,
    /// Track frames per physical px of drag (SCRATCH_S_PER_PX, scaled for
    /// the display's pixel density).
    frames_per_px: f64,
    /// Latest hand x (window px).
    x: f32,
    /// DIRGE_KEYS "scratch": a synthetic hand swinging back and forth
    /// (start time), for testing without a mouse.
    synthetic: Option<Instant>,
    /// Previous hand position (frames), when it was read, and the hand's
    /// smoothed velocity (frames/s).
    prev: f64,
    at: Instant,
    vel: f64,
    /// A controller's platter is the hand (not the mouse): its steps
    /// turned since it was touched.
    platter: Option<i64>,
    /// The platter pushed by its edge, untouched: where the motor alone
    /// would have the record now (frames, carried along at the set speed,
    /// or still while paused; the steps add to it), and when the edge last
    /// moved.
    edge: Option<(f64, Instant)>,
}

/// The hand's velocity is smoothed over this long (s) before it's sent to
/// the platter (the audio callback does the steering).
const HAND_VEL_S: f64 = 0.02;
/// In fullscreen, the cursor hides after this long without moving.
const CURSOR_HIDE: Duration = Duration::from_secs(2);
/// Popped-out window size and its gap from the screen's corner (logical px),
/// and how near an edge the cursor resizes it instead of moving it.
const POP_OUT: (f64, f64) = (640.0, 360.0);
const POP_OUT_GAP: f64 = 48.0;
const POP_OUT_EDGE: f64 = 8.0;
/// The card's border while a file is dragged over: time constants to light
/// and to fade (s).
const DRAG_GLOW_IN_S: f32 = 0.04;
const DRAG_GLOW_OUT_S: f32 = 0.12;
/// A drop's acknowledgement: the card's border latches with a blink, like
/// a catch going home: lit (LATCH_ON_S), dark (LATCH_GAP_S), lit again,
/// then falling with LATCH_S. Hard edges, so it reads as an event, not a
/// fade (about a third of a second in all). It delays nothing.
const LATCH_ON_S: f32 = 0.06;
const LATCH_GAP_S: f32 = 0.05;
const LATCH_S: f32 = 0.06;

/// The latch's level, 0-1, `t` s after a drop; None once it's over.
fn latch_at(t: f32) -> Option<f32> {
    if t < LATCH_ON_S {
        return Some(1.0);
    }
    if t < LATCH_ON_S + LATCH_GAP_S {
        return Some(0.0);
    }
    let v = (-(t - LATCH_ON_S - LATCH_GAP_S - LATCH_ON_S).max(0.0) / LATCH_S).exp();
    (v >= 0.01).then_some(v)
}

/// An eject's acknowledgement, the latch's counterpart: the catch letting
/// go. One flash (as long as the latch's), then a slower fall, so it reads
/// as a release rather than a catch: the same frame and lamps, from the
/// same value, so the card and the overview move together.
const EJECT_FALL_S: f32 = 0.12;

/// The eject's level, 0-1, `t` s after it; None once it's over.
fn eject_at(t: f32) -> Option<f32> {
    if t < LATCH_ON_S {
        return Some(1.0);
    }
    let v = (-(t - LATCH_ON_S) / EJECT_FALL_S).exp();
    (v >= 0.01).then_some(v)
}

/// A splice passing the needle in a wind: one flash, every lamp, half
/// the latch's light (a track gone by, not a tape gone in), on as long
/// and then a quick fall, so interludes half a second apart in a fast
/// wind still count as two.
const SPLICE_FLASH: f32 = 0.5;
const SPLICE_FALL_S: f32 = 0.06;
/// Farther than this (s of tape) in a frame isn't winding past a splice
/// but a jump (fast wind covers about 1 s a frame).
const SPLICE_TRAVEL_S: f64 = 4.0;

/// The splice flash's level, 0-1, `t` s after it; None once it's over.
fn splice_flash_at(t: f32) -> Option<f32> {
    if t < LATCH_ON_S {
        return Some(SPLICE_FLASH);
    }
    let v = SPLICE_FLASH * (-(t - LATCH_ON_S) / SPLICE_FALL_S).exp();
    (v >= 0.005).then_some(v)
}

/// Let go of something big (a decoded track: hundreds of MB) off the
/// main thread: freeing it is tens of ms, a hitched frame if done here.
fn let_go<T: Send + 'static>(x: T) {
    let _ = std::thread::Builder::new().name("let go".into()).spawn(move || drop(x));
}

/// The tape list's heading, from each track's (artist, album) tags: the
/// album when every track is tagged with the same one ("Artist — Album"
/// when they share an artist too); with any doubt (a track untagged, or two
/// albums), none.
fn tape_heading(tags: &[(Option<&str>, Option<&str>)]) -> Option<String> {
    let (&(artist, album), rest) = tags.split_first()?;
    let album = album?;
    if rest.iter().any(|&(_, b)| b != Some(album)) {
        return None;
    }
    Some(match artist {
        Some(a) if rest.iter().all(|&(r, _)| r == Some(a)) => format!("{a} \u{2014} {album}"),
        _ => album.to_string(),
    })
}

/// Level matching: the loudness a tape is brought to (LUFS: the ReplayGain
/// 2.0 reference), the true peak no boost may take it past (dBTP), and the
/// dim switch (dB). Changes ramp: a key press over LEVEL_RAMP_S, the
/// tape's measurement arriving over LEVEL_ARRIVE_S.
const LEVEL_TARGET_LUFS: f64 = -18.0;
const LEVEL_PEAK_CEILING: f64 = -1.0;
const DIM_DB: f64 = -20.0;
const LEVEL_RAMP_S: f64 = 0.03;
/// An arrow key held this long (s) stops being a jog and starts winding.
const WIND_HOLD_S: f64 = 0.25;
/// Cue / review is heard this much quieter (dB), as on a cassette deck: the
/// tape at several times speed isn't the listening, and it's shrill.
const CUE_DB: f64 = -12.0;
/// How fast the level goes to and from the cue's (s).
const CUE_LEVEL_S: f64 = 0.08;
const LEVEL_ARRIVE_S: f64 = 0.8;

/// The gain level matching gives a tape of loudness `lufs` and loudest true
/// peak `peak` (dB), and whether the peak ceiling held it back: down as far
/// as it takes, up only until the peak would reach LEVEL_PEAK_CEILING.
fn match_gain(lufs: f64, peak: f64) -> (f64, bool) {
    let want = LEVEL_TARGET_LUFS - lufs;
    let cap = LEVEL_PEAK_CEILING - peak;
    if want > cap && want > 0.0 { (cap.max(0.0), true) } else { (want, false) }
}

/// How long the overview takes to come up when its data arrives (s), like
/// a display's filaments warming.
const OV_WARM_S: f32 = 0.35;
/// The dot displays' unlit dots (a fraction of the grid colour): as a
/// cold deck stands, in room light, and with a tape in, when the lit dots
/// beside them pull the eye's contrast down and they recede. Not a change
/// in the panel, the eye's: the matrix comes into focus as a tape goes in.
const UNLIT_COLD: f32 = 0.07;
const UNLIT_LOADED: f32 = 0.025;
/// Its time constant (s), so the step takes about the overview's warm-up.
const UNLIT_TAU_S: f32 = 0.12;
/// The window size `C` shrinks to (logical px), and the starting size.
const COMPACT_SIZE: (f64, f64) = (640.0, 360.0);
const START_SIZE: (f64, f64) = (1600.0, 900.0);
/// How far the record moves per (logical) px of hand movement, whatever the
/// overview's span: 100 px is 0.6 s, about how far a hand moves vinyl.
const SCRATCH_S_PER_PX: f64 = 0.006;
/// A platter pushed by its edge: the push is over once the edge has been
/// still this long (s). (At a slow push the steps come 50 ms or more apart.)
const EDGE_IDLE_S: f64 = 0.25;
/// The lamp test waits this long after the deck stands empty (s): the
/// display powering up first.
const LAMP_TEST_AFTER_S: f32 = 0.5;
/// When a tape goes in, the lamp test powers down: its light falls (to 1/e
/// in this, s) as the supply drains, and the scan coasts to a stop (its
/// speed falling to 1/e in this).
const LAMP_DOWN_S: f32 = 0.10;
const LAMP_COAST_S: f32 = 0.12;
/// Two presses on the overview this close in time and space (logical px)
/// are a double-click: drop the needle where the second one landed.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
const DOUBLE_CLICK_PX: f32 = 8.0;
/// The mouse wheel over the overview: a second of tape per notch (tape
/// time, as the arrows' jogs and the overview's span are).
const WHEEL_NOTCH_S: f64 = 1.0;
/// A pixel-scrolling device (touchpad, free-spinning wheel): logical px of
/// travel per notch.
const WHEEL_PX: f64 = 40.0;
/// How long the wheel's last jog counts as where the needle is, while the
/// heard position catches up with it.
const WHEEL_AIM_FOR: Duration = Duration::from_millis(300);

/// How long space must be held before the tape pane appears (shorter is a
/// tap: play / pause).
const HOLD: Duration = Duration::from_millis(250);
/// How often to ask whether the window's minimized (a round trip to the
/// window system), and how often the deck ticks while it is.
const MINIMIZED_CHECK: Duration = Duration::from_millis(250);
const IDLE_TICK: Duration = Duration::from_millis(33);
/// Tape pane rows shown at once (it scrolls with the cue).
const TAPE_ROWS: usize = 30;

struct App {
    canvas: (u32, u32),
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    player: Option<Player>,
    /// A track being loaded to replace the current one (which keeps playing
    /// until it's ready).
    loading: Option<Prep>,
    /// The tape: the dropped tracks, in order, and which one is playing.
    tape: Vec<audio::TapeEntry>,
    tape_pos: usize,
    /// Where the needle is in the playing track (s; the last frame's), for
    /// the tape pane's running time.
    tape_secs: Option<f64>,
    tape_rx: Option<Receiver<audio::TapeBuilt>>,
    /// Something that went wrong, said on the card as NOTE (see note).
    notice: Option<(String, Instant)>,
    /// Files from the drop in progress (a multi-file drop arrives as one
    /// event per file).
    drops: Vec<PathBuf>,
    drop_at: Instant,
    /// The next track on the tape, decoded ahead for a gapless handoff.
    next: Option<Prep>,
    /// The track before, decoded too and queued the other way, so a record
    /// running backwards (played in reverse, or wound back) carries on into
    /// its end without a gap.
    behind: Option<Prep>,
    /// The track last left, kept decoded with its analysis, so dropping
    /// the needle back across a splice (to hear a transition again) is
    /// instant; and the playing track's audio, to keep it so when it's left.
    prev: Option<Prep>,
    cur_track: Option<Arc<Track>>,
    /// A track decoded ahead and then let go when the record went back over
    /// a splice (it no longer followed), kept (still decoding, if it was)
    /// so coming forward again doesn't decode it anew: rocking over a join
    /// costs nothing.
    spare: Option<Prep>,
    /// A needle drop sent to the running stream (Player::drop_on), adopted
    /// once the callback has taken it up.
    dropping: Option<Prep>,
    /// When space went down (None: not held, or the hold was cancelled).
    space_at: Option<Instant>,
    /// Tape pane cursor while space is held.
    cue: Option<usize>,
    /// Mouse position (window px) and the hand on the record, if any.
    cursor: [f32; 2],
    grab: Option<Grab>,
    /// DIRGE_KEYS "scratch" waiting for the overview strip to be drawn.
    scratch_pending: bool,
    /// A DJ controller's platters and Play (unadvertised; see controller.rs),
    /// and which platters are touched.
    controller: Receiver<controller::Control>,
    touched: [bool; 2],
    /// Varispeed: speed magnitude (1 ± VARISPEED_RANGE) and direction. Kept
    /// here so it carries on into the next track; not saved between runs.
    speed: f64,
    reverse: bool,
    /// The platter's speed under the pitch setting (see Platter); carries
    /// on into the next track like the pitch, not saved between runs.
    platter: Platter,
    /// While the record runs backwards: the track frame the scope mirrors
    /// its view about (see analysis::Mirrored).
    mirror: Option<i64>,
    /// The last press on the overview (when, window px): a second one soon
    /// after, nearby, drops the needle there.
    last_press: Option<(Instant, [f32; 2])>,
    /// The mouse wheel over the overview: notches turned, not yet jogged
    /// (fractions from fine wheels and touchpads wait for a whole one).
    wheel: f64,
    /// Where the wheel's last jog was headed on the tape (s), and when: the
    /// next notch counts from there while the heard position catches up.
    wheel_aim: Option<(f64, Instant)>,
    /// Fullscreen hides the cursor; moving the mouse shows it until it's
    /// been still for CURSOR_HIDE (never while a hand is on the record).
    cursor_shown_at: Option<Instant>,
    /// Popped out (`F`): a small borderless window kept on top. Holds what
    /// to restore: the window's size and position before.
    popped: Option<(PhysicalSize<u32>, Option<PhysicalPosition<i32>>)>,
    /// A file is being dragged over the window, and the card border's glow
    /// (0-1) following it: quick to come, slower to go.
    drag_over: bool,
    drag_glow: f32,
    /// The dot displays' unlit dots, easing between UNLIT_COLD and UNLIT_LOADED.
    unlit: f32,
    /// The platter's speed when the overview was last drawn (its travel
    /// over a frame takes the mean of the frame's two ends).
    ov_speed: f64,
    /// The tape time heard last frame (with its anchor), and when a splice
    /// last passed the needle while winding (the overview's flash).
    splice_seen: Option<(usize, f64)>,
    splice_at: Option<Instant>,
    /// When the last drop landed, for its acknowledgement (latch_at).
    dropped_at: Option<Instant>,
    /// When the tape was last ejected, for its acknowledgement (eject_at).
    ejected_at: Option<Instant>,
    /// DIRGE_KEYS "dropmark_hold": keep the drop's first moment (testing).
    drop_hold: bool,
    /// Listening level: dimmed (`U`), the tape's measured loudness (LUFS,
    /// loudest true peak dBTP) when level matching wants it, its
    /// measurement in progress (tagged with the tape it's for), the gain
    /// last sent to the player (dB) and how fast the next change goes (s).
    dim: bool,
    /// The mode switch: mono (both speakers the channels' average). Like
    /// dim, never saved: a forgotten switch would mishear every album.
    mono: bool,
    tape_level: Option<Option<(f64, f64)>>,
    gain_db: f64,
    gain_ramp: f64,
    /// The tape survey (every track measured in the background, for the
    /// overview across splices and the tape's loudness).
    survey: Option<survey::Survey>,
    /// The track whose start is the overview's time origin: kept while the
    /// tape plays on, so the columns run on across splices without a jump
    /// (re-anchored on the playing track when the lengths in between
    /// aren't known yet).
    ov_anchor: Option<usize>,
    /// Last frame's tape around the needle, for a double-click past a
    /// splice.
    ov_tape: Option<OvTape>,
    /// A needle drop waiting for its track to load: (tape index, frame,
    /// whether the record was turning: a drop doesn't start or stop it).
    needle_to: Option<(usize, f64, bool)>,
    /// The deck was last paused by hand (space, or the pause command), not
    /// stopped by the music running out: a new tape dropped in stays paused.
    /// Into a deck that ran out (or a cold one), it plays.
    hand_paused: bool,
    /// A new tape's first track waiting to load: whether it starts playing.
    tape_play: Option<bool>,
    /// The mark (`Q` sets it, `q` returns to it): one place on the tape, as
    /// (tape index, frame), like a deck's counter memory. Gone with the tape.
    mark: Option<(usize, f64)>,
    /// An arrow key held: its direction and when it went down (a tap jogs;
    /// held past WIND_HOLD_S, it winds), and whether it's winding now,
    /// lifted (fast wind, shift) or not (cue / review, heard).
    hold: Option<(f64, Instant)>,
    winding: Option<bool>,
    /// DIRGE_KEYS "wind:±2": shift held for the wind (testing).
    lift_test: bool,
    /// The overview's warm-up: when its data arrived after it stood cold
    /// (None: not warming), and whether it stood cold last frame.
    ov_warm: Option<Instant>,
    /// The overview's lamp test: when it begins (None: a tape's in the deck
    /// or on its way), and when a tape went in while it ran (its clock
    /// then): it powers down.
    lamp_test: Option<Instant>,
    lamp_off: Option<(Instant, f32)>,
    /// The lamp test's shuffle of its four paths, drawn when it starts.
    lamp_seed: u32,
    /// DIRGE_KEYS "lamppath:K": the lamp test held on one path (testing).
    lamp_path: Option<u32>,
    ov_was_cold: bool,
    /// After an eject: when to give freed memory back to the system again.
    trim_at: Option<Instant>,
    /// In compact mode (`C`): the window's size before, and whether it was
    /// maximized, to go back to.
    big: Option<(PhysicalSize<u32>, bool)>,
    /// The pointer's shape as last set (see update_cursor).
    cursor_icon: CursorIcon,
    /// The resize edge under the cursor in the popped-out window.
    edge: Option<ResizeDirection>,
    /// Tracks kept this session (`k`), saved as an M3U8 playlist.
    shortlist: shortlist::Shortlist,
    /// Whether the track playing is on the shortlist.
    kept: bool,
    /// Whole-file loudness analysis, computed in the background after loading.
    loudness: Option<Arc<FileLoudness>>,
    loudness_rx: Option<Receiver<FileLoudness>>,
    /// Whole-file tempo reading, computed in the background after loading.
    tempo: Option<TempoResult>,
    tempo_rx: Option<Receiver<TempoResult>>,
    /// The track's album art (None: still looking; Some(None): none).
    art: Option<Option<Arc<art::Art>>>,
    art_rx: Option<Receiver<Option<Arc<art::Art>>>>,
    /// The metronome: a ball swinging wall to wall on the measured beat grid.
    metro: Metro,
    strobe: Strobe,
    meters: Meters,
    sg: Spectrogram,
    rta: Rta,
    hist_roll: hist::Rolling,
    hist_rows: Vec<[f32; 2]>,
    hist_caption: String,
    rta_cols: Vec<[f32; 4]>,
    ov_cols: Vec<[f32; 4]>,
    /// DIRGE_KEYS waiting for the first track to load.
    pending_keys: Vec<String>,
    /// When DIRGE_KEYS held by "wait:S" go on.
    keys_at: Option<Instant>,
    readouts: Vec<(String, String)>,
    readouts_at: Instant,
    /// File card: title and (caption, value) columns.
    card_title: String,
    card_fields: Vec<(String, String)>,
    /// How many of the card's fields are the file's own facts (the rest
    /// are the playback path's): where a folded card starts its second row.
    card_file_fields: usize,
    /// The tape goes on after this track, and how much of it has played.
    card_more: bool,
    card_tape: Option<f32>,
    /// Running hardware playback streams (from /proc/asound), polled ~1/s.
    hw: Vec<audio::HwStream>,
    hw_at: Instant,
    /// Files from the command line (a tape, like a drop).
    pending_paths: Vec<PathBuf>,
    spectrum: Spectrum,
    spec_cols: Vec<[f32; 2]>,
    scope: Scope,
    /// Settings the waveform phosphor image was drawn with; a change clears it.
    scope_sig: Option<(LayoutMode, Lanes, Band, usize, usize, bool)>,
    /// Settings the left-panel beam image was drawn with; a change clears it.
    gonio_sig: Option<(LeftPanel, usize, Band, usize)>,
    segments: Vec<Segment>,
    cycles: Cycles,
    last_pos: f64,
    /// While the output is silent: the frame where sound stopped, and the
    /// running clock (frames) the analyzers are fed silence on.
    quiet: Option<(f64, f64)>,
    last_pt: Option<[f32; 2]>,
    clear_gonio: bool,
    last_frame: Instant,
    last_title: Instant,
    /// The window's minimized (checked every MINIMIZED_CHECK): nothing on
    /// screen to draw, so the deck runs on without drawing, at IDLE_TICK.
    minimized: bool,
    minimized_at: Instant,
    idle_next: Instant,
    last_reload_check: Instant,
    mods: ModifiersState,
    k: Knobs,
    /// Settings as last written to disk, and when they last changed.
    saved_settings: String,
    settings_changed: Option<Instant>,
    /// The sys-info pane (`I`), while it's open; the recent frames' timing
    /// (always kept, for it); and when the program started.
    sys: Option<syspane::SysPane>,
    frames: syspane::FrameRing,
    started: Instant,
    /// Rows currently rasterized into the help overlay (empty = hidden).
    help_shown: Vec<(String, String)>,
    /// The window height the overlay was last fitted to (px).
    help_fit: u32,
    /// DIRGE_STATS=1: print frame timing every 2 s.
    stats: Option<(Instant, u32, f32, f32)>,
}

impl App {
    fn new(canvas: (u32, u32), paths: Vec<PathBuf>) -> Self {
        Self {
            canvas,
            window: None,
            renderer: None,
            player: None,
            loading: None,
            tape: Vec::new(),
            tape_pos: 0,
            tape_secs: None,
            tape_rx: None,
            notice: None,
            drops: Vec::new(),
            drop_at: Instant::now(),
            next: None,
            prev: None,
            spare: None,
            behind: None,
            cur_track: None,
            dropping: None,
            space_at: None,
            cue: None,
            cursor: [0.0; 2],
            grab: None,
            scratch_pending: false,
            controller: controller::watch(),
            touched: [false; 2],
            last_press: None,
            wheel: 0.0,
            wheel_aim: None,
            speed: 1.0,
            platter: Platter::default(),
            reverse: false,
            mirror: None,
            cursor_shown_at: None,
            popped: None,
            big: None,
            ov_warm: None,
            lamp_test: None,
            lamp_off: None,
            lamp_seed: 0,
            lamp_path: None,
            ov_was_cold: true,
            trim_at: None,
            dim: false,
            mono: false,
            tape_level: None,
            survey: None,
            ov_anchor: None,
            ov_tape: None,
            needle_to: None,
            hand_paused: false,
            tape_play: None,
            mark: None,
            hold: None,
            winding: None,
            lift_test: false,
            gain_db: 0.0,
            gain_ramp: LEVEL_RAMP_S,
            drag_over: false,
            drag_glow: 0.0,
            unlit: UNLIT_COLD,
            ov_speed: 0.0,
            splice_seen: None,
            splice_at: None,
            dropped_at: None,
            ejected_at: None,
            drop_hold: false,
            edge: None,
            cursor_icon: CursorIcon::Default,
            shortlist: shortlist::Shortlist::open(),
            kept: false,
            loudness: None,
            loudness_rx: None,
            tempo: None,
            tempo_rx: None,
            art: None,
            art_rx: None,
            metro: Metro::default(),
            strobe: Strobe::default(),
            meters: Meters::new(),
            sg: Spectrogram::new(),
            rta: Rta::new(),
            hist_roll: hist::Rolling::new(),
            hist_rows: Vec::new(),
            hist_caption: String::new(),
            rta_cols: Vec::new(),
            ov_cols: Vec::new(),
            pending_keys: Vec::new(),
            keys_at: None,
            readouts: Vec::new(),
            readouts_at: Instant::now(),
            card_title: String::new(),
            card_fields: Vec::new(),
            card_file_fields: 1,
            card_more: false,
            card_tape: None,
            hw: Vec::new(),
            hw_at: Instant::now(),
            pending_paths: paths,
            spectrum: Spectrum::new(8192, 4, render::SPEC_COLS),
            spec_cols: vec![[analysis::DB_BOTTOM; 2]; render::SPEC_COLS],
            scope: Scope::default(),
            scope_sig: None,
            gonio_sig: None,
            segments: Vec::with_capacity(render::MAX_SEGMENTS),
            cycles: Cycles::default(),
            last_pos: 0.0,
            quiet: None,
            last_pt: None,
            clear_gonio: true,
            last_frame: Instant::now(),
            last_title: Instant::now(),
            minimized: false,
            minimized_at: Instant::now(),
            idle_next: Instant::now(),
            last_reload_check: Instant::now(),
            mods: ModifiersState::empty(),
            help_shown: Vec::new(),
            help_fit: 0,
            sys: None,
            frames: syspane::FrameRing::default(),
            started: Instant::now(),
            saved_settings: String::new(),
            settings_changed: None,
            stats: std::env::var_os("DIRGE_STATS").map(|_| (Instant::now(), 0, 0.0, 0.0)),
            k: Knobs::default(),
        }
    }

    /// Load tape track `index`; the current track plays on until it's ready.
    /// Uses the preloaded next track when that's the one.
    fn load(&mut self, index: usize) {
        if let Some(n) = self.next.take_if(|n| n.index == index) {
            eprintln!("loading {} (preloaded)", n.name);
            self.loading = Some(n);
        } else if let Some(p) = self.prev.take_if(|p| p.index == index) {
            eprintln!("loading {} (kept)", p.name);
            self.loading = Some(p);
        } else if let Some(b) = self.behind.take_if(|b| b.index == index) {
            eprintln!("loading {} (decoded behind)", b.name);
            self.loading = Some(b);
        } else if let Some(e) = self.tape.get(index) {
            eprintln!("loading {}", e.path.display());
            self.loading = Some(Prep::spawn(index, &e.path, self.k.crossover(), self.survey.as_ref()));
        }
    }

    fn poll_loading(&mut self) {
        // Tracks the audio callback let go of: freed off the frame.
        if let Some(gone) = self.player.as_ref().map(|p| p.sweep()).filter(|g| !g.is_empty()) {
            let_go(gone);
        }
        self.poll_tape();
        self.poll_track();
        // Only after the track is in place: for short files the analysis can
        // finish in the same frame the track arrives.
        if self.loading.is_none() {
            if let Some(rx) = &self.loudness_rx {
                // Each stage as it comes; the last one closes the channel.
                while let Ok(l) = rx.try_recv() {
                    let done = l.complete();
                    self.loudness = Some(Arc::new(l));
                    if done {
                        self.loudness_rx = None;
                        break;
                    }
                }
            }
            if let Some(rx) = &self.tempo_rx {
                if let Ok(r) = rx.try_recv() {
                    self.tempo = Some(r);
                    self.tempo_rx = None;
                }
            }
            if let Some(rx) = &self.art_rx {
                if let Ok(a) = rx.try_recv() {
                    self.art = Some(a);
                    self.art_rx = None;
                }
            }
        }
    }

    /// Say on the card what went wrong (a file left off, a track that
    /// wouldn't play, the audio output), not only on stderr: it stays while
    /// the deck stands still, 15 s while it plays, and the next drop clears
    /// it.
    fn note(&mut self, text: String) {
        const MAX: usize = 60;
        let text = if text.chars().count() > MAX { text.chars().take(MAX - 1).collect::<String>() + "\u{2026}" } else { text };
        self.notice = Some((text, Instant::now()));
    }

    /// Drops become tapes; the next track is decoded ahead and handed to
    /// the player for a gapless join; the tape moves on at a track's end.
    fn poll_tape(&mut self) {
        if !self.drops.is_empty() && self.drop_at.elapsed() > Duration::from_millis(150) {
            let paths = std::mem::take(&mut self.drops);
            self.notice = None;
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let _ = tx.send(audio::tape_from(&paths));
            });
            self.tape_rx = Some(rx);
        }
        if let Some(rx) = &self.tape_rx {
            if let Ok(built) = rx.try_recv() {
                self.tape_rx = None;
                let tape = built.tape;
                // What was left off, on the card: how many (first, where a
                // long line is cut), and the first of them.
                let n = built.skipped.len();
                let left_off = built.skipped.first().map(|(p, why)| {
                    let name = p.file_name().map_or(p.to_string_lossy(), |n| n.to_string_lossy());
                    format!("{name} {why}")
                });
                if tape.is_empty() {
                    eprintln!("nothing playable in that drop");
                    self.note(match left_off {
                        None => "nothing playable in that drop".into(),
                        Some(l) if n == 1 => format!("nothing playable: {l}"),
                        Some(l) => format!("nothing playable ({n} files): {l}; \u{2026}"),
                    });
                } else {
                    if let Some(l) = left_off {
                        self.note(if n == 1 { format!("1 left off: {l}") } else { format!("{n} left off: {l}; \u{2026}") });
                    }
                    eprintln!("tape: {} track(s)", tape.len());
                    self.tape = tape;
                    self.tape_level = None;
                    let paths = self.tape.iter().map(|e| e.path.clone()).collect();
                    self.survey = Some(survey::Survey::new(paths, 0, self.k.crossover()));
                    self.ov_anchor = None;
                    self.needle_to = None;
                    self.mark = None;
                    // Paused by hand, it stays paused; otherwise it plays
                    // (the deck had run out, was playing, or was cold).
                    self.tape_play = Some(!self.hand_paused);
                    // The tracks kept or decoded ahead were the old tape's.
                    self.prev = None;
                    self.spare = None;
                    self.behind = None;
                    self.cur_track = None;
                    self.next = None;
                    self.cue = None;
                    // (The first track is claimed from the survey as it
                    // loads, before the survey's workers start.)
                    self.load(0);
                    if let Some(sv) = &self.survey {
                        sv.run();
                    }
                }
            }
        }
        if self.loading.is_some() || self.player.is_none() {
            return;
        }
        let advance = self.player.as_mut().map_or(Advance::None, |p| p.poll_advance());
        if advance == Advance::Dropped {
            if let Some(d) = self.dropping.take() {
                eprintln!("{}: needle dropped (same stream)", d.name);
                self.adopt(d);
            }
        }
        if self.dropping.is_some() {
            return;
        }

        // Decode the tracks either side once the current one's analysis is
        // done (or take one from where it was kept, if it's the one last
        // left), and queue them both ways for gapless handoffs. (Winding,
        // or played backwards, at once: the tape may get there before the
        // analysis is done.)
        let winding = self.hold.is_some_and(|_| self.winding.is_some());
        let backwards = self.player.as_ref().is_some_and(|p| p.speed() < 0.0);
        let settled = self.loudness.as_ref().is_some_and(|l| l.complete());
        // (A hand on the record may take it over a splice any moment.)
        let held = self.grab.is_some();
        let want_behind = self.tape_pos.checked_sub(1);
        if self.behind.as_ref().is_some_and(|b| Some(b.index) != want_behind) {
            let_go(self.behind.take());
        }
        if let (Some(i), None) = (want_behind, &self.behind) {
            if winding || backwards || settled || held {
                self.behind = Some(match self.prev.take_if(|p| p.index == i) {
                    Some(p) => p,
                    None => Prep::spawn(i, &self.tape[i].path, self.k.crossover(), self.survey.as_ref()),
                });
            }
        }
        if let (Some(b), Some(p)) = (&mut self.behind, &self.player) {
            b.poll();
            if let (Some(t), None) = (&b.track, b.queued) {
                b.queued = Some(p.queue_prev(Some(t.clone())));
            }
        }
        let want = self.tape_pos + 1;
        if want < self.tape.len() && self.next.is_none() && (winding || settled || held) {
            self.next = Some(match self.prev.take_if(|p| p.index == want).or_else(|| self.spare.take_if(|p| p.index == want)) {
                Some(p) => p,
                None => Prep::spawn(want, &self.tape[want].path, self.k.crossover(), self.survey.as_ref()),
            });
        }
        if let (Some(n), Some(p)) = (&mut self.next, &self.player) {
            n.poll();
            if let (Some(t), None) = (&n.track, n.queued) {
                n.queued = Some(p.queue_next(t.clone()));
            }
        }

        if advance == Advance::Gapless || advance == Advance::GaplessBack {
            // On across a splice, gaplessly (playing, wound, played
            // backwards, or a hand on the record).
            self.cross(advance == Advance::GaplessBack);
        } else if self.player.as_ref().is_some_and(|p| p.finished()) && want < self.tape.len() {
            // End of a track that couldn't be joined (different sample rate,
            // or not decoded in time): start the next one as soon as it's ready.
            self.load(want);
        }
    }

    /// The player has carried on across a splice (`back`: into the track
    /// before): take up the track it's on, the one queued that way, found by
    /// which track it is (not by counting: a hand rocking over the join
    /// can cross and come back between two looks, and that's no change at
    /// all). Everything that was going on carries on: a hand stays on the
    /// record, and the instruments run on through the join, their places
    /// moved to the new track's frames, as the tape did.
    fn cross(&mut self, back: bool) {
        let Some(on) = self.player.as_ref().map(|p| p.track.clone()) else { return };
        let is = |p: &Option<Prep>| p.as_ref().and_then(|p| p.track.as_ref()).is_some_and(|t| Arc::ptr_eq(t, &on));
        let prep = if is(&self.next) {
            self.next.take()
        } else if is(&self.behind) {
            self.behind.take()
        } else if is(&self.prev) {
            self.prev.take()
        } else {
            None
        };
        let Some(prep) = prep else {
            eprintln!("across a splice onto a track not held here (index unknown): left as it was");
            return;
        };
        eprintln!("{}: continuing{} (gapless)", prep.name, if back { " back" } else { "" });
        // Positions in the track left, in the new one's frames.
        let left = self.cur_track.as_ref().map_or(0.0, |t| t.frames() as f64);
        let d = if back { on.frames() as f64 } else { -left };
        if back {
            // The track two ahead now no longer follows (the one just left
            // is next): kept spare, for coming forward again.
            let_go(std::mem::replace(
                &mut self.spare,
                self.next.take().map(|mut n| {
                    n.queued = None;
                    n
                }),
            ));
        }
        self.take_up(prep);
        if let Some(g) = &mut self.grab {
            g.pos0 += d;
            g.prev += d;
            if let Some((ride, _)) = &mut g.edge {
                *ride += d;
            }
        }
        self.last_pos += d;
        if let Some(q) = &mut self.quiet {
            q.0 += d;
            q.1 += d;
        }
        if let Some(m) = &mut self.mirror {
            *m += d as i64;
        }
        self.meters.shift(d);
        self.rta.shift(d);
        self.scope.shift(d);
        // (The spectrogram draws a track's own history; the rolling
        // histogram and the return map start afresh in the new track.)
        self.sg.invalidate();
        self.hist_roll.reset();
        self.cycles = Cycles::default();
    }

    /// Make `prep`'s analysis (and tape position) the current one, from a
    /// standstill: the views start afresh.
    fn adopt(&mut self, prep: Prep) {
        self.take_up(prep);
        self.reset_views();
    }

    /// Make `prep`'s analysis (and tape position) the current one.
    fn take_up(&mut self, prep: Prep) {
        // Keep the track being left (see prev).
        if let Some(track) = self.cur_track.take().filter(|_| prep.index != self.tape_pos) {
            let r = self.retire(track);
            let_go(self.prev.replace(r));
        }
        self.cur_track = prep.track.clone();
        self.tape_pos = prep.index;
        if let Some(s) = &self.survey {
            s.focus(prep.index);
        }
        self.kept = self.tape.get(self.tape_pos).is_some_and(|e| self.shortlist.contains(&e.path));
        self.loudness = prep.loud;
        self.loudness_rx = (!self.loudness.as_ref().is_some_and(|l| l.complete())).then_some(prep.loud_rx);
        self.tempo = prep.tempo;
        self.tempo_rx = self.tempo.is_none().then_some(prep.tempo_rx);
        self.art = prep.art;
        self.art_rx = self.art.is_none().then_some(prep.art_rx);
    }

    /// The playing track and its analysis, as a Prep to come back to (its
    /// analysis still arriving if it was).
    fn retire(&mut self, track: Arc<Track>) -> Prep {
        fn idle<T>() -> Receiver<T> {
            channel().1
        }
        Prep {
            index: self.tape_pos,
            name: track.name.clone(),
            track_rx: idle(),
            loud_rx: self.loudness_rx.take().unwrap_or_else(idle),
            tempo_rx: self.tempo_rx.take().unwrap_or_else(idle),
            art_rx: self.art_rx.take().unwrap_or_else(idle),
            track: Some(track),
            loud: self.loudness.take(),
            tempo: self.tempo.take(),
            art: self.art.take(),
            failed: false,
            error: None,
            queued: None,
        }
    }

    /// Eject (DELETE): the tape comes out and the deck stands cold, as at
    /// launch. The sound stops at once (pulled from the head, not faded:
    /// the amp doesn't do anything here), the instruments run down as
    /// they do after the music stops, the card says NO TAPE and the lamp
    /// test comes back. Everything held for the tape is let go: the decoded
    /// tracks, the survey, the analysis, the player and its stream. Kept:
    /// the settings, the shortlist, the window.
    fn eject(&mut self) {
        let had = self.player.is_some() || !self.tape.is_empty() || self.loading.is_some() || self.tape_rx.is_some() || !self.drops.is_empty();
        if !had {
            return;
        }
        eprintln!("eject");
        self.hand_up();
        // The instruments carry on from where they were, now fed silence.
        if self.quiet.is_none() {
            self.quiet = Some((self.last_pos, self.last_pos));
        }
        self.player = None;
        self.loading = None;
        self.tape = Vec::new();
        self.tape_pos = 0;
        self.tape_rx = None;
        self.drops = Vec::new();
        self.next = None;
        self.behind = None;
        self.prev = None;
        self.spare = None;
        self.cur_track = None;
        self.dropping = None;
        self.space_at = None;
        self.cue = None;
        self.mirror = None;
        self.wheel = 0.0;
        self.wheel_aim = None;
        self.hold = None;
        self.winding = None;
        self.tape_level = None;
        self.survey = None;
        self.ov_anchor = None;
        self.ov_tape = None;
        self.needle_to = None;
        self.hand_paused = false;
        self.tape_play = None;
        self.mark = None;
        self.kept = false;
        self.loudness = None;
        self.loudness_rx = None;
        self.tempo = None;
        self.tempo_rx = None;
        self.art = None;
        self.art_rx = None;
        self.metro = Metro::default();
        self.ov_cols = Vec::new();
        self.ov_warm = None;
        self.ov_was_cold = true;
        self.dropped_at = None;
        self.ejected_at = Some(Instant::now());
        // What described the file goes with it.
        self.sg.invalidate();
        self.hist_roll.reset();
        self.cycles = Cycles::default();
        self.scope_sig = None;
        trim_heap();
        // Decodes and the survey still running finish into nothing a
        // moment later: give their memory back then too.
        self.trim_at = Some(Instant::now() + Duration::from_secs(2));
    }

    fn reset_views(&mut self) {
        self.hand_up();
        self.spectrum.reset();
        self.last_pos = 0.0;
        self.last_pt = None;
        self.clear_gonio = true;
        self.scope.reset();
        self.scope_sig = None;
        self.meters.reset();
        self.sg.invalidate();
        self.rta.reset();
        self.hist_roll.reset();
        self.cycles = Cycles::default();
    }

    /// DIRGE_KEYS, in order; "wait:S" holds the rest for S seconds.
    fn run_pending_keys(&mut self) {
        if self.keys_at.is_some() {
            return;
        }
        while !self.pending_keys.is_empty() {
            let k = self.pending_keys.remove(0);
            if let Some(s) = k.strip_prefix("wait:").and_then(|s| s.parse::<f64>().ok()) {
                self.keys_at = Some(Instant::now() + Duration::from_secs_f64(s));
                return;
            }
            self.command(&k);
        }
    }

    fn poll_track(&mut self) {
        let Some(prep) = &mut self.loading else { return };
        prep.poll();
        if prep.failed {
            let why = prep.error.take().unwrap_or_default();
            let name = prep.name.clone();
            self.loading = None;
            self.tape_play = None;
            self.note(format!("{name}: {why}"));
            return;
        }
        let Some(track) = prep.track.clone() else { return };
        let prep = self.loading.take().unwrap();
        eprintln!("{}: {} Hz, {:.1} s", track.name, track.sample_rate, track.duration_secs());
        // Dropped onto this track past a splice: the needle goes down there.
        let (from, playing) = self.needle_to.take().filter(|&(i, ..)| i == prep.index).map_or((0.0, true), |(_, f, pl)| (f, pl));
        // A new tape: play / pause as poll_tape decided, not as the old one was.
        let tape_play = self.tape_play.take();
        let playing = tape_play.unwrap_or(playing);
        // At the stream's rate, the record changes under the needle without
        // stopping the stream (adopted when the callback takes it up).
        if let Some(p) = &mut self.player {
            if p.drop_on(track.clone(), from, tape_play == Some(true)) {
                let_go(self.next.take());
                self.dropping = Some(prep);
                return;
            }
        }
        self.player = None; // stop the old stream before opening a new one
        // A queued track belonged to the old stream; decode ahead again
        // (and queue the one behind again, in the new stream).
        let_go(self.next.take());
        if let Some(b) = &mut self.behind {
            b.queued = None;
        }
        match Player::new(track, self.varispeed(), 10f64.powf(self.gain_db / 20.0), self.mono, from, playing) {
            Ok(p) => {
                self.player = Some(p);
                self.adopt(prep);
                self.run_pending_keys();
            }
            Err(e) => {
                eprintln!("audio output failed: {e}");
                self.note(format!("audio output failed: {e}"));
            }
        }
    }

    /// Space released: a tap plays / pauses; after a hold, drop the needle
    /// on the cued track.
    fn space_up(&mut self) {
        let held = self.space_at.take();
        if let Some(c) = self.cue.take() {
            if c != self.tape_pos {
                self.load(c);
            }
        } else if held.is_some() {
            self.play_pause();
        }
    }

    /// Mouse down on the overview strip: a hand on the record. Dragging moves
    /// the record under the playhead (right pulls earlier audio back: plays
    /// backwards); holding still stops it.
    fn hand_down(&mut self) {
        if self.grab.is_some() {
            return;
        }
        let (Some(r), Some(p)) = (&self.renderer, &self.player) else { return };
        let Some([x, y]) = r.window_to_canvas(self.cursor[0], self.cursor[1]) else { return };
        let Some(rect) = r.overview_rect() else { return };
        if x < rect[0] || x > rect[0] + rect[2] || y < rect[1] || y > rect[1] + rect[3] {
            return;
        }
        let pos0 = p.engine_pos();
        p.set_grab(true);
        let fpp = self.frames_per_px(p.track.sample_rate);
        let x = self.cursor[0];
        self.grab = Some(Grab { x0: x, pos0, frames_per_px: fpp, x, synthetic: None, prev: pos0, at: Instant::now(), vel: 0.0, platter: None, edge: None });
    }

    /// A press on the overview strip: the second of a double-click lifts the
    /// needle and drops it at the tape time under the cursor (the strip
    /// spans the overview span with now at its center; past a splice, on
    /// that track), and returns true.
    /// Otherwise remembers the press and returns false.
    fn needle_drop(&mut self) -> bool {
        let (Some(r), Some(_)) = (&self.renderer, &self.player) else { return false };
        let (Some([x, y]), Some(rect)) = (r.window_to_canvas(self.cursor[0], self.cursor[1]), r.overview_rect()) else {
            return false;
        };
        if x < rect[0] || x > rect[0] + rect[2] || y < rect[1] || y > rect[1] + rect[3] {
            self.last_press = None;
            return false;
        }
        let now = Instant::now();
        let near = self.window.as_ref().map_or(1.0, |w| w.scale_factor()) as f32 * DOUBLE_CLICK_PX;
        let double = self.last_press.take().is_some_and(|(at, [px, py])| {
            now.duration_since(at) <= DOUBLE_CLICK && (self.cursor[0] - px).hypot(self.cursor[1] - py) <= near
        });
        if !double {
            self.last_press = Some((now, self.cursor));
            return false;
        }
        let off = ((x - (rect[0] + rect[2] / 2.0)) / rect[2]) as f64 * OVERVIEW_S[self.k.overview_span];
        self.drop_needle(off);
        true
    }

    /// Tape time (s) under the needle, as heard: None while the overview's
    /// tape isn't this track's yet.
    fn tape_time(&self) -> Option<f64> {
        let p = self.player.as_ref()?;
        let ov = self.ov_tape.as_ref().filter(|ov| ov.cur == self.tape_pos)?;
        Some(ov.start + p.audible_pos() / p.track.sample_rate as f64)
    }

    /// Drop the needle `off` s of tape from where it is: in this track, or
    /// past a splice, that track, loaded with the needle there. A jump past
    /// the tape's ends stops at them (as far as the tracks are measured).
    /// Returns the tape time it went to, where that's known.
    fn drop_needle(&mut self, off: f64) -> Option<f64> {
        let p = self.player.as_ref()?;
        let at = self.ov_tape.as_ref().filter(|ov| ov.cur == self.tape_pos).and_then(|ov| {
            let t = ov.start + p.audible_pos() / p.track.sample_rate as f64 + off;
            // No further than the known tape's ends: its first frame, or
            // the last one of the furthest track measured.
            let known: Vec<_> = ov.tracks.iter().filter_map(|&(i, s, l)| l.map(|(f, r)| (i, s, f, r))).collect();
            let &(_, lo, _, _) = known.first()?;
            let &(_, s_end, f_end, r_end) = known.last()?;
            let t = t.clamp(lo, s_end + (f_end as f64 - 1.0) / r_end as f64);
            known.iter().find_map(|&(i, s, f, r)| {
                (t >= s && t < s + f as f64 / r as f64).then_some((i, ((t - s) * r as f64).min(f as f64 - 1.0), t))
            })
        });
        match at {
            Some((i, f, t)) if i != self.tape_pos => {
                self.needle_to = Some((i, f, p.is_playing()));
                self.load(i);
                Some(t)
            }
            Some((_, _, t)) => {
                p.seek_to(p.audible_pos() + off * p.track.sample_rate as f64);
                Some(t)
            }
            None => {
                p.seek_to(p.audible_pos() + off * p.track.sample_rate as f64);
                None
            }
        }
    }

    /// The mouse wheel turned over the overview: `notches` (down positive:
    /// forward, as through a page; fractions add up), a thumb on the reel.
    fn wheel_turned(&mut self, notches: f64) {
        if self.player.is_some() && self.over_overview() {
            self.wheel += notches;
        }
    }

    /// Whether the cursor is over the overview strip.
    /// The pointer: an open hand over the overview while there's a tape to
    /// take hold of, a closed one while a hand is on the record (the strip
    /// is the deck's one touchable surface: the hand says so); a resize
    /// arrow at a popped-out window's edge; else the arrow. Set each frame
    /// (only when it changes), so it follows a tape going in or the strip
    /// going away under a still pointer too.
    fn update_cursor(&mut self) {
        let want = if self.mouse_held() {
            CursorIcon::Grabbing
        } else if let Some(e) = self.edge.filter(|_| self.popped.is_some()) {
            CursorIcon::from(e)
        } else if self.player.is_some() && self.over_overview() {
            CursorIcon::Grab
        } else {
            CursorIcon::Default
        };
        if want != self.cursor_icon {
            self.cursor_icon = want;
            if let Some(w) = &self.window {
                w.set_cursor(want);
            }
        }
    }

    fn over_overview(&self) -> bool {
        let Some(r) = &self.renderer else { return false };
        let (Some([x, y]), Some(rect)) = (r.window_to_canvas(self.cursor[0], self.cursor[1]), r.overview_rect()) else {
            return false;
        };
        x >= rect[0] && x <= rect[0] + rect[2] && y >= rect[1] && y <= rect[1] + rect[3]
    }

    /// A right click on the overview: its next span (15 s, 30 s, 1 min,
    /// 2 min, round again), as `N` does: wider for the shape of the tape,
    /// closer for a beat, without leaving the mouse. Not while a hand is on
    /// the record.
    fn span_click(&mut self) {
        if self.grab.is_none() && self.over_overview() {
            self.k.overview_span = (self.k.overview_span + 1) % OVERVIEW_S.len();
        }
    }

    /// Each frame: the wheel's whole notches, all of this frame's in one
    /// jog of a second of tape each (a quick spin is one clean jump, not a
    /// stutter). Not while a hand holds the tape (the record, the held
    /// space bar, a winding arrow); held back while a track loads.
    fn wheel_jog(&mut self) {
        if self.grab.is_some() || self.space_at.is_some() || self.cue.is_some() || self.hold.is_some() {
            self.wheel = 0.0;
            return;
        }
        let n = self.wheel.trunc();
        if n == 0.0 || self.loading.is_some() || self.needle_to.is_some() {
            return;
        }
        let Some(heard) = self.tape_time() else { return };
        self.wheel -= n;
        // A jog takes a moment to be heard: from the last one's aim (carried
        // on by the tape running since) while that's recent.
        let run = self.player.as_ref().map_or(0.0, |p| if p.is_playing() { self.varispeed() } else { 0.0 });
        let from = match self.wheel_aim {
            Some((t, at)) if at.elapsed() < WHEEL_AIM_FOR => t + at.elapsed().as_secs_f64() * run,
            _ => heard,
        };
        let to = self.drop_needle(from + n * WHEEL_NOTCH_S - heard);
        self.wheel_aim = to.map(|t| (t, Instant::now()));
    }

    /// Where the mark is, for the card and the help pane: its time in this
    /// track, or its track and time (just the track while that one's rate
    /// isn't known yet).
    fn mark_text(&self) -> Option<String> {
        let (i, f) = self.mark?;
        let here = i == self.tape_pos;
        let rate = if here {
            self.player.as_ref().map(|p| p.track.sample_rate)
        } else {
            match self.survey.as_ref().map(|sv| sv.get(i)) {
                Some(survey::Slot::Ready { rate, .. }) => Some(rate),
                _ => None,
            }
        };
        Some(rate.map_or(format!("track {}", i + 1), |r| card::mark((!here).then_some(i + 1), f / r as f64)))
    }

    /// Each frame: a held arrow key winds the tape once it's clearly a hold
    /// (heard, cue / review; with shift, lifted off the heads: fast wind,
    /// silent), and the wind carries on across splices: at the end of a
    /// track with nothing queued (the start, winding back), the needle goes
    /// down on the next (the previous one's end) and the wind runs on.
    fn wind(&mut self) {
        let Some(p) = &self.player else { return };
        // Played backwards, the record runs on into the track before (the
        // deck waits at this one's start for it), as winding back does.
        p.set_more_behind(self.tape_pos > 0);
        let Some((dir, _)) = self.hold.filter(|(_, at)| at.elapsed().as_secs_f64() >= WIND_HOLD_S) else {
            self.cross_splice();
            return;
        };
        let lifted = self.mods.shift_key() || self.lift_test;
        if self.winding != Some(lifted) {
            eprintln!("{} {} at {:.2} s ({})", if lifted { "fast wind" } else { "cue" }, if dir > 0.0 { "\u{25b6}" } else { "\u{25c0}" }, p.audible_pos() / p.track.sample_rate as f64, p.track.name);
            // Into or out of a cue: the level follows promptly.
            self.gain_ramp = CUE_LEVEL_S;
            self.winding = Some(lifted);
        }
        p.set_wind(dir * if lifted { audio::LIFTED_SPEED } else { audio::CUE_SPEED }, lifted);
        self.cross_splice();
    }

    /// The deck run up against this track's edge (winding, or played
    /// backwards to its start) with the tape going on past it: the needle
    /// goes down on the next track's start (the previous one's end).
    fn cross_splice(&mut self) {
        let Some(p) = &self.player else { return };
        if self.loading.is_some() || self.dropping.is_some() {
            return;
        }
        let edge = p.wind_edge();
        let playing = p.is_playing();
        if edge > 0 && self.tape_pos + 1 < self.tape.len() {
            self.needle_to = Some((self.tape_pos + 1, 0.0, playing));
            self.load(self.tape_pos + 1);
        } else if edge < 0 && self.tape_pos > 0 {
            // (Clamped to that track's end when it's put on.)
            self.needle_to = Some((self.tape_pos - 1, f64::INFINITY, playing));
            self.load(self.tape_pos - 1);
        }
    }

    /// The arrow key's up (or the window's lost): stop winding, and the
    /// motor takes the tape back.
    fn wind_stop(&mut self) {
        self.hold = None;
        if self.winding.take().is_some() {
            self.gain_ramp = CUE_LEVEL_S;
            if let Some(p) = &self.player {
                p.set_wind(0.0, false);
                eprintln!("wind off at {:.2} s ({})", p.audible_pos() / p.track.sample_rate as f64, p.track.name);
            }
        }
    }

    /// The overview's columns: as many as fit the panel, but none finer
    /// than OV_MIN_BLOCKS analysis blocks.
    fn ov_cols(&self, bands: bool) -> usize {
        let fit = self.renderer.as_ref().map_or(if bands { render::BAND_COLS } else { render::OVERVIEW_COLS }, |r| r.overview_cols(bands));
        let finest = (OVERVIEW_S[self.k.overview_span] / (OV_MIN_BLOCKS * meters::BLOCK_SECS)).floor() as usize;
        fit.min(finest).max(16)
    }

    /// The waveform overview's columns: one a pixel of the canvas across
    /// the strip (render::WAVE_COLS at most).
    fn wave_cols(&self) -> usize {
        self.renderer.as_ref().map_or(render::WAVE_COLS, |r| r.wave_cols()).max(16)
    }

    /// `Q`: mark the place under the needle (replacing any mark).
    fn set_mark(&mut self) {
        // Not mid-change: the needle is between records.
        if self.loading.is_some() || self.dropping.is_some() {
            return;
        }
        if let Some(p) = &self.player {
            self.mark = Some((self.tape_pos, p.audible_pos()));
        }
    }

    /// `q`: back to the mark, in this track or past a splice, playing or
    /// stopped as the record was (a locate moves the tape, not the
    /// transport), with the platter settled on the motor: a throw's coast
    /// doesn't carry on from the mark. Nothing without a mark.
    fn to_mark(&mut self) {
        let (Some((i, f)), Some(p)) = (self.mark, &self.player) else { return };
        if self.loading.is_some() || self.dropping.is_some() {
            return;
        }
        p.settle();
        if i == self.tape_pos {
            p.seek_to(f);
        } else {
            self.needle_to = Some((i, f, p.is_playing()));
            self.load(i);
        }
    }

    fn frames_per_px(&self, sample_rate: u32) -> f64 {
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        SCRATCH_S_PER_PX * sample_rate as f64 / scale
    }

    fn start_synthetic_scratch(&mut self) {
        let (Some(p), Some(_)) = (&self.player, self.renderer.as_ref().and_then(|r| r.overview_rect())) else { return };
        self.scratch_pending = false;
        let pos0 = p.engine_pos();
        p.set_grab(true);
        let x = 0.0;
        let fpp = self.frames_per_px(p.track.sample_rate);
        self.grab = Some(Grab {
            x0: x,
            pos0,
            frames_per_px: fpp,
            x,
            synthetic: Some(Instant::now()),
            prev: pos0,
            at: Instant::now(),
            vel: 0.0,
            platter: None,
            edge: None,
        });
    }

    fn hand_up(&mut self) {
        if self.grab.take().is_some() {
            if let Some(p) = &self.player {
                p.set_grab(false);
            }
        }
    }

    /// The mouse's hand on the record, not a platter's.
    fn mouse_held(&self) -> bool {
        self.grab.as_ref().is_some_and(|g| g.platter.is_none())
    }

    /// The mouse let go (or the window lost focus): its hand comes off the
    /// record; a platter's stays, wherever the focus is.
    fn mouse_up(&mut self) {
        if self.mouse_held() {
            self.hand_up();
        }
    }

    /// Each frame: a controller's messages. Touching a platter puts a hand
    /// on the record (unless the mouse has it) as the mouse does, and
    /// turning it moves the record one turn of a 33 1/3 record per turn;
    /// the last platter let go lets go of the record.
    fn platter_poll(&mut self) {
        while let Ok(m) = self.controller.try_recv() {
            match m {
                controller::Control::Play => self.play_pause(),
                controller::Control::Touch(d, down) => {
                    self.touched[d] = down;
                    let any = self.touched.iter().any(|&t| t);
                    if let Some(g) = self.grab.as_mut().filter(|g| any && g.edge.is_some()) {
                        // A hand comes down on a platter being pushed: it
                        // holds the record where the push had it.
                        g.edge = None;
                        g.pos0 = g.prev;
                        g.platter = Some(0);
                    } else if any && self.grab.is_none() {
                        self.platter_down(false);
                    } else if !any && self.grab.as_ref().is_some_and(|g| g.platter.is_some()) {
                        self.hand_up();
                    }
                }
                controller::Control::Turn(d, n) => {
                    if let Some(s) = self.grab.as_mut().and_then(|g| g.platter.as_mut()).filter(|_| self.touched[d]) {
                        *s += n as i64;
                    }
                }
                controller::Control::Edge(n) => {
                    if self.touched.iter().any(|&t| t) || n == 0 {
                        continue;
                    }
                    if self.grab.is_none() {
                        self.platter_down(true);
                    }
                    if let Some(g) = self.grab.as_mut().filter(|g| g.edge.is_some()) {
                        *g.platter.as_mut().unwrap() += n as i64;
                        g.edge.as_mut().unwrap().1 = Instant::now();
                    }
                }
            }
        }
        // The edge left alone a moment: the push is over, the motor has
        // the record (already at its speed: nothing to hear).
        if self.grab.as_ref().and_then(|g| g.edge).is_some_and(|(_, t)| t.elapsed().as_secs_f64() > EDGE_IDLE_S) {
            self.hand_up();
        }
    }

    /// The speed the motor holds the platter at (times normal): the set
    /// speed playing, still paused.
    fn motor_speed(&self) -> f64 {
        match &self.player {
            Some(p) if p.is_playing() => self.varispeed(),
            _ => 0.0,
        }
    }

    /// A controller's platter takes the record: touched on top (`edge`
    /// false), the hand holds it; pushed by its edge, the hand rides along
    /// at the motor's speed (so taking hold is silent) and adds the push.
    fn platter_down(&mut self, edge: bool) {
        let motor = if edge { self.motor_speed() } else { 0.0 };
        let Some(p) = &self.player else { return };
        let pos0 = p.engine_pos();
        let vel = motor * p.track.sample_rate as f64;
        p.set_grab(true);
        p.set_hand(pos0, vel);
        let now = Instant::now();
        self.grab = Some(Grab {
            x0: 0.0,
            pos0,
            frames_per_px: 0.0,
            x: 0.0,
            synthetic: None,
            prev: pos0,
            at: now,
            vel,
            platter: Some(0),
            edge: edge.then_some((pos0, now)),
        });
    }

    /// Play / pause, as a tap of the space bar: at the end of the tape's
    /// last track, from its start again.
    fn play_pause(&mut self) {
        if let Some(p) = &self.player {
            if !p.is_playing() && p.audible_pos() >= p.track.frames() as f64 - 1.0 {
                p.seek_to(0.0);
            }
            p.toggle_pause();
            self.hand_paused = !p.is_playing();
        }
    }

    /// With a hand on the record, on every mouse move and every frame: tell
    /// the platter where the hand is and how fast it's moving.
    fn steer(&mut self) {
        let motor = self.motor_speed();
        let (Some(g), Some(p)) = (&mut self.grab, &self.player) else { return };
        // (A platter's hand is where its steps say: nothing to read here.)
        if let Some(t0) = g.synthetic {
            // Two seconds of back-and-forth, half a second per swing.
            let t = t0.elapsed().as_secs_f64();
            if t > 2.0 {
                self.hand_up();
                return;
            }
            // ±40 px at 2 Hz: up to about 3x speed, a typical scratch.
            g.x = g.x0 + (40.0 * (std::f64::consts::TAU * 2.0 * t).sin()) as f32;
        } else if g.platter.is_none() {
            g.x = self.cursor[0];
        }
        let sr = p.track.sample_rate as f64;
        // (On across a splice into a neighbour the player has; else to the
        // track's ends.)
        let (lo, hi) = p.reach();
        let now = Instant::now();
        let dt = now.duration_since(g.at).as_secs_f64();
        if let Some((ride, _)) = &mut g.edge {
            *ride = (*ride + motor * sr * dt).clamp(lo, hi);
        }
        let base = g.edge.map_or(g.pos0, |(ride, _)| ride);
        let hand = match g.platter {
            Some(steps) => base + steps as f64 / controller::STEPS_PER_TURN * controller::TURN_S * sr,
            None => g.pos0 - (g.x - g.x0) as f64 * g.frames_per_px,
        }
        .clamp(lo, hi);
        g.at = now;
        if dt > 0.0 {
            let raw = (hand - g.prev) / dt;
            g.vel += (raw - g.vel) * (1.0 - (-dt / HAND_VEL_S).exp());
        }
        g.prev = hand;
        p.set_hand(hand, g.vel);
        if std::env::var_os("DIRGE_SCRATCH_LOG").is_some() {
            let rec = p.engine_pos();
            eprintln!("hand {hand:9.0}  record {rec:9.0}  error {:6.1} ms  hand speed {:+.2}", (hand - rec) / sr * 1000.0, g.vel / sr);
        }
    }

    /// `k`: keep the track playing on this session's shortlist, or take it
    /// off again.
    fn keep(&mut self) {
        let (Some(p), Some(e)) = (&self.player, self.tape.get(self.tape_pos)) else { return };
        let label = match &e.artist {
            Some(a) => format!("{a} - {}", e.title),
            None => e.title.clone(),
        };
        match self.shortlist.toggle(&e.path, p.track.duration_secs(), &label) {
            Ok(kept) => {
                self.kept = kept;
                eprintln!("{} {label} ({})", if kept { "kept" } else { "un-kept" }, self.shortlist.file().display());
            }
            Err(e) => eprintln!("could not write {}: {e}", self.shortlist.file().display()),
        }
    }

    /// The scope's on-screen readout: lane names, its settings in scope
    /// terms (time per division, vertical gain, trigger, acquisition, band),
    /// and which lanes the trigger watches.
    fn scope_readout(&self) -> render::ScopeText {
        let k = &self.k;
        let hz = |f: f32| if f >= 1000.0 { format!("{} kHz", strip::num(f as f64 / 1000.0, 1)) } else { format!("{f:.0} Hz") };
        let xo = k.crossover();
        let lanes: Vec<String> = match (k.band, k.lanes) {
            (Band::Stack, _) => vec!["HIGH".into(), "MID".into(), "LOW".into()],
            (_, Lanes::MidSide) => vec!["M".into(), "S".into()],
            (_, Lanes::Mono) => vec!["M".into()],
            (_, Lanes::LeftRight) => vec!["L".into(), "R".into()],
        };
        let div = TIMEBASE_MS[k.timebase] / 10.0;
        let mut parts = vec![
            format!("{} ms/div", strip::num(div, if div < 1.0 { 1 } else { 0 })),
            format!("×{}", ZOOM[k.zoom]),
        ];
        match k.band {
            Band::Low => parts.push(format!("< {}", hz(xo.low_hz))),
            Band::Mid => parts.push(format!("{} – {}", hz(xo.low_hz), hz(xo.high_hz))),
            Band::High => parts.push(format!("> {}", hz(xo.high_hz))),
            Band::Full | Band::Stack => {}
        }
        match k.acquisition {
            Acquisition::Sample => {}
            Acquisition::Average => parts.push(format!("avg {}", DEPTH[k.depth])),
            Acquisition::Envelope => parts.push(format!("env {}", DEPTH[k.depth])),
        }
        parts.push(match k.trigger {
            Trigger::Free => "free run".into(),
            Trigger::Trace => "trig".into(),
            Trigger::Low => format!("trig low < {}", hz(xo.low_hz)),
        });
        // (▸: the lanes whose sweep starts rising through zero. Triggered
        // on the low band, that's only a lane showing the low band.)
        let trig = match (k.trigger, k.band, k.lanes) {
            (Trigger::Free, ..) => vec![],
            (_, Band::Stack, _) => vec![2],
            (Trigger::Low, Band::Full | Band::Mid | Band::High, _) => vec![],
            (_, _, Lanes::MidSide | Lanes::Mono) => vec![0],
            (_, _, Lanes::LeftRight) => vec![0, 1],
        };
        render::ScopeText { lanes, readout: parts.join("   ·   "), trig }
    }

    /// Take in the tape's loudness once the survey has measured every
    /// track, and keep the player's gain at the listening level (ramped:
    /// see gain_ramp).
    fn apply_level(&mut self) {
        if self.tape_level.is_none() {
            if let Some(g) = self.survey.as_ref().and_then(|s| s.gating()) {
                let r = g.and_then(|t| meters::tape_loudness(&t));
                eprintln!("tape loudness: {r:?}");
                self.tape_level = Some(r);
                self.gain_ramp = LEVEL_ARRIVE_S;
            }
        }
        let (g, _) = self.level();
        if g != self.gain_db {
            if let Some(p) = &self.player {
                // 0 dB is exactly 1: the gain stage steps aside (bit-exact).
                p.set_gain(10f64.powf(g / 20.0), self.gain_ramp);
            }
            self.gain_db = g;
            self.gain_ramp = LEVEL_RAMP_S;
        }
    }

    /// The listening level now: gain (dB), and the card's LEVEL field.
    fn level(&self) -> (f64, String) {
        let db = |g: f64| if g.abs() < 0.05 { "0.0 dB".to_string() } else { format!("{}{:.1} dB", if g > 0.0 { "+" } else { "\u{2212}" }, g.abs()) };
        let (g, text) = match (self.k.level_match, self.tape_level) {
            (false, _) => (0.0, "raw".to_string()),
            (true, None) => (0.0, "\u{00b7}\u{00b7}\u{00b7}".to_string()),
            (true, Some(None)) => (0.0, "\u{2014}".to_string()),
            (true, Some(Some((lufs, peak)))) => {
                let (g, limited) = match_gain(lufs, peak);
                (g, if limited { format!("{} \u{00b7} peak", db(g)) } else { db(g) })
            }
        };
        let (g, text) = if self.dim { (g + DIM_DB, format!("dim {}", db(DIM_DB))) } else { (g, text) };
        if self.winding == Some(false) { (g + CUE_DB, format!("cue {}", db(CUE_DB))) } else { (g, text) }
    }

    /// `C`: compact mode. The window shrinks to COMPACT_SIZE (where it is)
    /// and goes back to its size before, maximized if it was, on the way
    /// out. Fullscreen or popped out, only the layout changes: the window is
    /// already the size you chose.
    fn toggle_compact(&mut self) {
        self.k.compact = !self.k.compact;
        let Some(w) = self.window.clone() else { return };
        if self.popped.is_some() || w.fullscreen().is_some() {
            return;
        }
        if self.k.compact {
            self.big = Some((w.inner_size(), w.is_maximized()));
            if w.is_maximized() {
                w.set_maximized(false);
            }
            let _ = w.request_inner_size(LogicalSize::new(COMPACT_SIZE.0, COMPACT_SIZE.1));
        } else {
            match self.big.take() {
                Some((size, max)) => {
                    let _ = w.request_inner_size(size);
                    if max {
                        w.set_maximized(true);
                    }
                }
                // Started in compact mode: the starting size.
                None => {
                    let _ = w.request_inner_size(LogicalSize::new(START_SIZE.0, START_SIZE.1));
                }
            }
        }
    }

    /// `F`: pop out to a small borderless window in the screen's
    /// bottom-right corner, kept above other windows; again to go back.
    fn toggle_pop_out(&mut self) {
        let Some(w) = self.window.clone() else { return };
        if let Some((size, pos)) = self.popped.take() {
            w.set_decorations(true);
            w.set_window_level(if std::env::var_os("DIRGE_ON_TOP").is_some() {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
            let _ = w.request_inner_size(size);
            if let Some(p) = pos {
                w.set_outer_position(p);
            }
            w.set_cursor(CursorIcon::Default);
            w.set_cursor_visible(true);
            self.cursor_icon = CursorIcon::Default;
            self.edge = None;
            self.cursor_shown_at = None;
            return;
        }
        if w.fullscreen().is_some() {
            w.set_fullscreen(None);
        }
        self.popped = Some((w.inner_size(), w.outer_position().ok()));
        let scale = w.scale_factor();
        let size = PhysicalSize::new((POP_OUT.0 * scale) as u32, (POP_OUT.1 * scale) as u32);
        w.set_decorations(false);
        w.set_window_level(WindowLevel::AlwaysOnTop);
        let _ = w.request_inner_size(size);
        if let Some(m) = w.current_monitor() {
            let (mp, ms) = (m.position(), m.size());
            let gap = (POP_OUT_GAP * scale) as i32;
            w.set_outer_position(PhysicalPosition::new(
                mp.x + ms.width as i32 - size.width as i32 - gap,
                mp.y + ms.height as i32 - size.height as i32 - gap,
            ));
        }
        // The cursor hides when still, as in fullscreen.
        self.cursor_shown_at = Some(Instant::now());
    }

    /// Popped out: which edge or corner (if any) the cursor is on, for
    /// resizing a window with no frame.
    fn edge_at(&self) -> Option<ResizeDirection> {
        let w = self.window.as_ref()?;
        let size = w.inner_size();
        let e = (POP_OUT_EDGE * w.scale_factor()) as f32;
        let [x, y] = self.cursor;
        let (l, r) = (x < e, x > size.width as f32 - e);
        let (t, b) = (y < e, y > size.height as f32 - e);
        use ResizeDirection::*;
        Some(match (l, r, t, b) {
            (true, _, true, _) => NorthWest,
            (_, true, true, _) => NorthEast,
            (true, _, _, true) => SouthWest,
            (_, true, _, true) => SouthEast,
            (true, ..) => West,
            (_, true, ..) => East,
            (_, _, true, _) => North,
            (_, _, _, true) => South,
            _ => return None,
        })
    }

    /// Fullscreen and the popped-out window hide a still cursor.
    fn hides_cursor(&self) -> bool {
        self.popped.is_some() || self.window.as_ref().is_some_and(|w| w.fullscreen().is_some())
    }

    fn mouse_down(&mut self) {
        if self.popped.is_some() {
            if let (Some(d), Some(w)) = (self.edge, &self.window) {
                let _ = w.drag_resize_window(d);
                return;
            }
        }
        if self.needle_drop() {
            return;
        }
        self.hand_down();
        if self.grab.is_none() && self.popped.is_some() {
            if let Some(w) = &self.window {
                let _ = w.drag_window();
            }
        }
    }

    fn move_cue(&mut self, d: i64) {
        if let Some(c) = &mut self.cue {
            *c = (*c as i64 + d).clamp(0, self.tape.len().saturating_sub(1) as i64) as usize;
        }
    }

    /// Tape pane: number, title and length per track; ▸ marks the cue, •
    /// the track playing and ◆ tracks on the shortlist. The artist is left out when it's the same on
    /// every track (an album), as on a tape's track list.
    fn tape_rows(&self, cue: usize) -> Vec<(String, String)> {
        let mmss = |s: f64| format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64);
        let one_artist = self.tape.windows(2).all(|w| w[0].artist == w[1].artist);
        let titles: Vec<String> = self
            .tape
            .iter()
            .map(|e| match (&e.artist, one_artist) {
                (Some(a), false) => format!("{a} \u{2014} {}", e.title),
                _ => e.title.clone(),
            })
            .collect();
        let w = titles.iter().map(|t| t.chars().count()).max().unwrap_or(0).min(56);
        let start = cue.saturating_sub(TAPE_ROWS / 2).min(self.tape.len().saturating_sub(TAPE_ROWS));
        // The album heads the list, as on a J-card, when the tape is one;
        // after it, in brackets, the time into the tape and its total
        // (when every length is known). Across a splice the needle may be
        // a moment into the neighbour, which the sum follows.
        let heading = tape_heading(&self.tape.iter().map(|e| (e.artist.as_deref(), e.album.as_deref())).collect::<Vec<_>>());
        let total: Option<f64> = self.tape.iter().map(|e| e.secs).sum();
        let clock = total.map(|t| {
            let before: f64 = self.tape.iter().take(self.tape_pos).filter_map(|e| e.secs).sum();
            match self.tape_secs {
                Some(s) => format!("{} / {}", mmss((before + s).clamp(0.0, t)), mmss(t)),
                None => mmss(t),
            }
        });
        let head = (heading.is_some() || clock.is_some()).then(|| {
            // (Its own width, the pane widening for it, up to a card title's.)
            let h = heading.unwrap_or_default();
            let h: String = if h.chars().count() > 64 { h.chars().take(63).chain(['…']).collect() } else { h };
            let line = match clock {
                Some(c) if h.is_empty() => format!("[{c}]"),
                Some(c) => format!("{h} [{c}]"),
                None => h,
            };
            [(String::new(), line), (String::new(), String::new())]
        });
        head.into_iter()
            .flatten()
            .chain(self.tape.iter().enumerate().skip(start).take(TAPE_ROWS).map(|(i, e)| {
                let t = &titles[i];
                let title: String = if t.chars().count() > w { t.chars().take(w - 1).chain(['…']).collect() } else { t.clone() };
                let mark = if i == cue { '▸' } else { ' ' };
                let now = if i == self.tape_pos { '•' } else { ' ' };
                let kept = if self.shortlist.contains(&e.path) { '◆' } else { ' ' };
                (
                    format!("{mark} {:02}", i + 1),
                    format!("{title:<w$}  {:>5} {now} {kept}", e.secs.map(mmss).unwrap_or_default()),
                )
            }))
            .collect()
    }

    fn key(&mut self, ev: &KeyEvent, el: &ActiveEventLoop) {
        let shift = self.mods.shift_key();
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                // While space is held, Esc cancels the cue instead of quitting.
                if self.space_at.is_some() {
                    self.space_at = None;
                    self.cue = None;
                } else {
                    el.exit()
                }
            }
            Key::Named(NamedKey::Delete) => self.eject(),
            // Play / pause happens on release, once it's clear this was a tap.
            Key::Named(NamedKey::Space) => {
                if !ev.repeat {
                    self.space_at = Some(Instant::now());
                }
            }
            // Jog along the tape, across splices.
            // (A held key's repeats are the wind's, not more jogs.)
            Key::Named(NamedKey::ArrowRight | NamedKey::ArrowLeft) if ev.repeat => {}
            Key::Named(NamedKey::ArrowRight) => {
                self.drop_needle(if shift { 30.0 } else { 5.0 });
                self.hold = Some((1.0, Instant::now()));
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.drop_needle(if shift { -30.0 } else { -5.0 });
                self.hold = Some((-1.0, Instant::now()));
            }
            Key::Named(NamedKey::Home) => {
                if let Some(p) = &self.player {
                    p.seek_to(0.0)
                }
            }
            Key::Named(NamedKey::ArrowUp) if self.cue.is_some() => self.move_cue(-1),
            Key::Named(NamedKey::ArrowDown) if self.cue.is_some() => self.move_cue(1),
            Key::Named(NamedKey::ArrowUp) => self.k.bright = (self.k.bright + 1).min(BRIGHT_HIGH),
            Key::Named(NamedKey::ArrowDown) => self.k.bright = (self.k.bright - 1).max(BRIGHT_LOW),
            Key::Named(NamedKey::Tab) => self.k.layout = self.k.layout.next(),
            Key::Character(c) => self.command(c.as_str()),
            _ => {}
        }
    }

    /// The set speed with its direction (negative: reverse): the
    /// platter's, times the pitch.
    fn varispeed(&self) -> f64 {
        let s = self.platter.ratio() * self.speed;
        if self.reverse { -s } else { s }
    }

    /// Change the set speed by `d` (clamped to the fader's range, on its
    /// 0.1% steps), or flip direction; the motor ramps to it.
    fn nudge_speed(&mut self, d: f64, flip: bool) {
        let r = audio::VARISPEED_RANGE;
        self.speed = (((self.speed + d) * 1000.0).round() / 1000.0).clamp(1.0 - r, 1.0 + r);
        self.reverse ^= flip;
        if let Some(p) = &self.player {
            p.set_varispeed(self.varispeed());
        }
    }

    /// Single-character controls (also used by DIRGE_KEYS for testing).
    fn command(&mut self, c: &str) {
        match c {
            // Varispeed, keyboard only: ±0.1%, ±1%, reverse, back to 1x.
            "," => self.nudge_speed(-0.001, false),
            "." => self.nudge_speed(0.001, false),
            "<" => self.nudge_speed(-0.01, false),
            ">" => self.nudge_speed(0.01, false),
            "/" => self.nudge_speed(0.0, true),
            ";" => self.nudge_speed(1.0 - self.speed, false),
            // The platter: normal / 45 at 33 / half speed; the motor takes
            // it there.
            "'" => {
                self.platter = self.platter.next();
                self.nudge_speed(0.0, false);
            }
            // Tape hold, for DIRGE_KEYS testing: hold / up / down / release.
            "hold" => {
                self.space_at = Some(Instant::now());
                self.cue = (!self.tape.is_empty()).then_some(self.tape_pos);
            }
            "up" => self.move_cue(-1),
            "down" => self.move_cue(1),
            "release" => self.space_up(),
            // Synthetic scratch on the overview, for DIRGE_KEYS testing.
            "scratch" => self.scratch_pending = true,
            // A file held over the window, for DIRGE_KEYS testing.
            "hover" => self.drag_over = true,
            // A drop's acknowledgement (the latch), for testing.
            "dropmark" => self.dropped_at = Some(Instant::now()),
            // ...held at its first moment, for screenshots.
            "dropmark_hold" => self.drop_hold = true,
            // DIRGE_KEYS "drop:S": a double-click S s of tape from the needle.
            // DIRGE_KEYS "wind:D": an arrow key held (D: ±1 cue / review, ±2
            // fast wind), until "unwind".
            c if c.starts_with("wind:") => {
                if let Ok(d) = c[5..].parse::<f64>() {
                    self.lift_test = d.abs() > 1.5;
                    self.hold = Some((d.signum(), Instant::now() - Duration::from_secs(1)));
                }
            }
            "unwind" => {
                self.wind_stop();
                self.lift_test = false;
            }
            // DIRGE_KEYS "lamp:S": the lamp test's clock wound on S s.
            c if c.starts_with("lamp:") => {
                if let (Ok(d), Some(t)) = (c[5..].parse::<f32>(), self.lamp_test) {
                    self.lamp_test = t.checked_sub(Duration::from_secs_f32(d));
                }
            }
            // DIRGE_KEYS "lamppath:K": the lamp test held on path K (0 rows,
            // 1 diagonals, 2 spiral, 3 columns, 4 meander, 5 stitch, 6 worm).
            c if c.starts_with("lamppath:") => self.lamp_path = c[9..].parse().ok(),
            // DIRGE_KEYS "tape:PATH": PATH dropped onto the window.
            c if c.starts_with("tape:") => {
                self.drops.push(PathBuf::from(&c[5..]));
                self.drop_at = Instant::now();
                self.drag_over = false;
                self.drag_glow = 0.0;
                self.dropped_at = Some(Instant::now());
            }
            // DIRGE_KEYS "wheel:N": N notches of the wheel over the overview.
            c if c.starts_with("wheel:") => {
                if let Ok(n) = c[6..].parse::<f64>() {
                    self.wheel += n;
                }
            }
            c if c.starts_with("drop:") => {
                if let Ok(off) = c[5..].parse() {
                    self.drop_needle(off);
                }
            }
            "eject" => self.eject(),
            // DIRGE_KEYS "playing?": play / pause, and why, to stderr (testing).
            "playing?" => {
                if let Some(p) = &self.player {
                    eprintln!("playing? {} (hand paused {}) {:.1} s into {}", p.is_playing(), self.hand_paused, p.audible_pos() / p.track.sample_rate as f64, p.track.name);
                }
            }
            // DIRGE_KEYS "at:S": the needle to S s into the track (testing;
            // negative: S s before its end).
            c if c.starts_with("at:") => {
                if let (Ok(t), Some(p)) = (c[3..].parse::<f64>(), &self.player) {
                    let sr = p.track.sample_rate as f64;
                    let f = if t < 0.0 { p.track.frames() as f64 + t * sr } else { t * sr };
                    p.seek_to(f);
                    p.settle();
                }
            }
            // DIRGE_KEYS "sysdump": the sys-info pane's rows to stderr, read
            // now (testing: to check them against other tools).
            "sysdump" => {
                let mut pane = syspane::SysPane::open(self);
                std::mem::swap(&mut self.sys, &mut Some(pane));
                let rows = self.sys_rows();
                eprintln!("sysdump {}", std::process::id());
                for (k, v) in rows {
                    eprintln!("  {k:<10} {v}");
                }
                pane = self.sys.take().unwrap();
                drop(pane);
            }
            "pause" => {
                if let Some(p) = &self.player {
                    p.toggle_pause();
                    self.hand_paused = !p.is_playing();
                }
            }
            "F" => self.toggle_pop_out(),
            "f" => {
                if self.popped.is_some() {
                    self.toggle_pop_out();
                }
                if let Some(w) = &self.window {
                    let fs = w.fullscreen().is_some();
                    w.set_fullscreen((!fs).then_some(Fullscreen::Borderless(None)));
                    w.set_cursor_visible(fs);
                    self.cursor_shown_at = None;
                }
            }
            "g" => self.k.grid = !self.k.grid,
            // The controls, and the machine under them: one overlay, either.
            "i" => {
                self.k.help = !self.k.help || self.sys.is_some();
                self.sys = None;
            }
            "I" => {
                self.sys = match self.sys {
                    Some(_) => None,
                    None => Some(syspane::SysPane::open(self)),
                };
                self.k.help = false;
            }
            "z" => {
                self.k.zoom = (self.k.zoom + 1) % ZOOM.len();
                self.clear_gonio = true;
            }
            "p" => self.k.persistence = (self.k.persistence + 1) % PERSISTENCE.len(),
            "t" => {
                self.k.tilt = (self.k.tilt + 1) % TILT.len();
                self.spectrum.reset();
            }
            // Compact mode, and its two instruments on w.
            "C" => self.toggle_compact(),
            // Listening level: raw / level matched, and the dim switch.
            "u" => {
                self.k.level_match = !self.k.level_match;
                self.gain_ramp = LEVEL_RAMP_S;
            }
            "U" => {
                self.dim = !self.dim;
                self.gain_ramp = LEVEL_RAMP_S;
            }
            // The mode switch: stereo / mono.
            "y" => {
                self.mono = !self.mono;
                if let Some(p) = &self.player {
                    p.set_mono(self.mono);
                }
            }
            "w" if self.k.compact => self.k.compact_wave = !self.k.compact_wave,
            "w" => self.k.right = self.k.right.next(),
            // b and r act on the instrument on screen (compact mode shows
            // its own, whatever the full screen's right panel is). Compact's
            // waveform has fixed settings, so they leave it alone.
            "b" | "r" if self.k.compact && self.k.compact_wave => {}
            "b" => {
                if self.k.view().right == RightPanel::Bars {
                    self.k.bars_res = match self.k.bars_res {
                        Resolution::Third => Resolution::Octave,
                        Resolution::Octave => Resolution::Third,
                    };
                } else if self.k.right == RightPanel::Spectrogram {
                    self.k.span = (self.k.span + 1) % SPAN_S.len();
                } else {
                    self.k.timebase = (self.k.timebase + 1) % TIMEBASE_MS.len();
                }
            }
            "r" => {
                if self.k.view().right == RightPanel::Bars {
                    self.k.bars_response = match self.k.bars_response {
                        Response::Fast => Response::Slow,
                        Response::Slow => Response::Fast,
                    };
                } else if self.k.compact && self.k.compact_wave {
                    // Compact's waveform is always triggered: on the trace
                    // or the low band.
                    self.k.trigger = if self.k.view().trigger == Trigger::Low { Trigger::Trace } else { Trigger::Low };
                } else {
                    self.k.trigger = self.k.trigger.next();
                }
            }
            "a" => self.k.acquisition = self.k.acquisition.next(),
            "A" => self.k.depth = (self.k.depth + 1) % DEPTH.len(),
            "m" => {
                self.k.lanes = match self.k.lanes {
                    Lanes::LeftRight => Lanes::MidSide,
                    Lanes::MidSide | Lanes::Mono => Lanes::LeftRight,
                }
            }
            "c" => self.k.phosphor = !self.k.phosphor,
            "e" => self.k.band = self.k.band.next(),
            "l" => self.k.left = self.k.left.next(),
            "d" => {
                if self.k.left == LeftPanel::Histogram {
                    self.k.hist_window = (self.k.hist_window + 1) % (HIST_WINDOW_S.len() + 1);
                } else {
                    self.k.delay = (self.k.delay + 1) % DELAY_MS.len();
                }
            }
            "s" => {
                self.k.hist_scale = match self.k.hist_scale {
                    hist::Scale::Linear => hist::Scale::Log,
                    hist::Scale::Log => hist::Scale::Linear,
                }
            }
            "h" => self.k.theme = self.k.theme.next(),
            "v" => self.k.meters = !self.k.meters,
            "n" => self.k.overview = self.k.overview.next(),
            "j" => self.k.card = !self.k.card,
            "k" => self.keep(),
            "q" => self.to_mark(),
            "Q" => self.set_mark(),
            "x" => self.k.metronome = !self.k.metronome,
            "N" => self.k.overview_span = (self.k.overview_span + 1) % OVERVIEW_S.len(),
            // Named-key tokens for DIRGE_KEYS (never produced by typing).
            "tab" => self.k.layout = self.k.layout.next(),
            "fwd" => {
                if let Some(p) = &self.player {
                    p.seek_to(p.audible_pos() + 30.0 * p.track.sample_rate as f64);
                }
            }
            "o" => self.k.smoothing = (self.k.smoothing + 1) % SMOOTHING.len(),
            "[" => self.k.sync_ms -= 5.0,
            "]" => self.k.sync_ms += 5.0,
            _ => {}
        }
    }

    /// Build this frame's beam path for the left panel: every sub-sample from
    /// where the last frame stopped up to the current position, so no audio is
    /// skipped. `src` is the full track or a band-filtered excerpt of it.
    /// Sound is back after a silent stretch: the analyzers' running state
    /// (filters, ballistics, the beam) carries on from where the silence
    /// left it, at the record's real position, rather than seeing a seek.
    fn rebase(&mut self, real: f64) {
        self.last_pos = real;
        self.meters.rebase(real);
        self.rta.rebase(real);
        self.scope.rebase(real);
    }

    fn trace_beam(&mut self, src: &dyn Frames, sr: f64, pos: f64) -> bool {
        self.segments.clear();
        let delta = pos - self.last_pos;
        if delta == 0.0 {
            return false;
        }
        if self.k.left == LeftPanel::ReturnMap {
            return self.trace_cycles(src, sr, pos, delta);
        }
        let mut start = self.last_pos;
        if delta.abs() > 0.25 * sr {
            // Seek or stall: start fresh from one frame's worth of audio.
            start = (pos - sr / 60.0).max(0.0);
            self.last_pt = None;
        }
        let g = render::GONIO_SIZE as f32;
        let zoom = ZOOM[self.k.zoom];
        let unit = zoom * render::GONIO_SCALE * g;
        let mode = self.k.left;
        let tau = DELAY_MS[self.k.delay] / 1000.0 * sr;
        let point = |t: f64| -> ([f32; 2], f32) {
            let (l, r) = analysis::sample_at(src, t);
            // Stereo position: which channel is louder right now.
            let pan = (r.abs() - l.abs()) / (l.abs() + r.abs()).max(1e-9);
            let p = match mode {
                // (The histogram doesn't show the beam image; the return map
                // has its own tracer.)
                LeftPanel::Goniometer | LeftPanel::Histogram | LeftPanel::ReturnMap | LeftPanel::Art => {
                    let (x, y) = ((r - l) * 0.5, (l + r) * 0.5);
                    [g * 0.5 + x * unit, g * 0.5 - y * unit]
                }
                LeftPanel::Polar => {
                    // Angle from mid/side (polarity folded into the upper half),
                    // radius = the louder channel, so full scale is a semicircle.
                    let (mut m, mut sd) = ((l + r) * 0.5, (r - l) * 0.5);
                    if m < 0.0 {
                        (m, sd) = (-m, -sd);
                    }
                    let phi = sd.atan2(m);
                    let rad = l.abs().max(r.abs()) * zoom * render::POLAR_RADIUS * g;
                    [g * 0.5 + rad * phi.sin(), render::POLAR_ORIGIN_Y * g - rad * phi.cos()]
                }
                LeftPanel::Phase => {
                    let (l0, r0) = analysis::sample_at(src, t - tau);
                    let (x, y) = ((l + r) * 0.5, (l0 + r0) * 0.5);
                    [g * 0.5 + x * unit, g * 0.5 - y * unit]
                }
            };
            (p, pan)
        };
        // Energy per segment, normalized so brightness doesn't depend on sample rate.
        let mut e = (48_000.0 / (sr * UPSAMPLE)) as f32;
        let dots = mode == LeftPanel::Polar;
        if dots {
            e *= POLAR_DOT_ENERGY;
        }
        // Sub-sample grid is anchored to absolute track time, so the path is
        // identical regardless of frame timing.
        // Backwards (a hand pulling the record back): the beam retraces the
        // same path in reverse, as it would with the reversed audio.
        let back = pos < start;
        let (mut k, k_end) = if back {
            ((start * UPSAMPLE).ceil() as i64 - 1, (pos * UPSAMPLE).ceil() as i64)
        } else {
            ((start * UPSAMPLE).floor() as i64 + 1, (pos * UPSAMPLE).floor() as i64)
        };
        let mut prev = self.last_pt.unwrap_or_else(|| point(start).0);
        while if back { k >= k_end } else { k <= k_end } {
            let (p, pan) = point(k as f64 / UPSAMPLE);
            let a = if dots { p } else { prev };
            self.segments.push(Segment { a, b: p, e, pan });
            prev = p;
            k += if back { -1 } else { 1 };
        }
        self.last_pt = Some(prev);
        self.last_pos = pos;
        true
    }

    /// Cycle return map: find rising zero crossings of the mid signal (linear
    /// interpolation between samples gives sub-sample timing), and plot each
    /// cycle's frequency against the next one's as a beam dot.
    fn trace_cycles(&mut self, src: &dyn Frames, sr: f64, pos: f64, delta: f64) -> bool {
        let end = pos.floor() as i64;
        let stale = self.cycles.next.is_none_or(|n| n > end || (end - n) as f64 > 0.25 * sr);
        if !(0.0..=0.25 * sr).contains(&delta) || stale {
            // Seek or stall: start fresh from one frame's worth of audio.
            let start = (end - (sr / 60.0) as i64).max(1);
            let (l, r) = src.frame(start - 1);
            self.cycles = Cycles { next: Some(start), prev: (l + r) * 0.5, ..Default::default() };
        }
        let g = render::GONIO_SIZE as f32;
        let (lo, hi) = (render::RMAP_LO, render::RMAP_HI);
        let (f0, f1) = render::RMAP_F;
        let span = (f1 / f0).ln();
        let chart = |f: f64| -> Option<f32> {
            let u = ((f as f32) / f0).ln() / span;
            (0.0..=1.0).contains(&u).then_some(lo + u * (hi - lo))
        };
        let c = &mut self.cycles;
        let mut i = c.next.unwrap_or(end);
        while i < end {
            let (l, r) = src.frame(i);
            let x = (l + r) * 0.5;
            c.el += (l * l) as f64;
            c.er += (r * r) as f64;
            if c.prev < 0.0 && x >= 0.0 {
                let t = (i - 1) as f64 + (c.prev / (c.prev - x)) as f64;
                if let Some(lt) = c.last_t {
                    let period = t - lt;
                    if let Some(pp) = c.last_period {
                        if let (Some(a), Some(b)) = (chart(sr / pp), chart(sr / period)) {
                            let pan = if c.el + c.er > 1e-20 { ((c.er - c.el) / (c.er + c.el)) as f32 } else { 0.0 };
                            let p = [g * a, g * (1.0 - b)];
                            self.segments.push(Segment { a: p, b: p, e: CYCLE_DOT_ENERGY, pan });
                        }
                    }
                    c.last_period = Some(period);
                }
                c.last_t = Some(t);
                c.el = 0.0;
                c.er = 0.0;
            }
            c.prev = x;
            i += 1;
        }
        c.next = Some(end);
        self.last_pos = pos;
        true
    }

    /// One frame, seen through the effective settings (Knobs::view: compact
    /// mode's fixed deck), then the real ones put back and saved. Nothing in
    /// frame_inner may change settings (they'd be dropped with the view).
    fn frame(&mut self) {
        // (Loading can run DIRGE_KEYS, which change the real settings.)
        self.poll_loading();
        if self.keys_at.is_some_and(|t| Instant::now() >= t) {
            self.keys_at = None;
            self.run_pending_keys();
        }
        self.wind();
        self.wheel_jog();
        self.apply_level();
        if self.minimized {
            // Nothing to see: the instruments and the screen rest (they
            // pick up from the record's place on return, as after a seek),
            // while the tape runs on, and the controller's platters and the
            // title (the taskbar's) keep up with it.
            self.platter_poll();
            if self.last_title.elapsed() > Duration::from_millis(250) {
                self.last_title = Instant::now();
                self.update_title();
            }
        } else {
            let view = self.k.view();
            let real = std::mem::replace(&mut self.k, view);
            self.frame_inner();
            self.k = real;
        }
        self.autosave(Instant::now(), false);
    }

    fn frame_inner(&mut self) {
        let now = Instant::now();
        self.update_cursor();
        let frame_ms = now.duration_since(self.last_frame).as_secs_f32() * 1000.0;
        let dt = (frame_ms / 1000.0).min(0.1);
        self.last_frame = now;
        if let Some(t) = self.cursor_shown_at {
            if self.mouse_held() {
                self.cursor_shown_at = Some(now);
            } else if now.duration_since(t) > CURSOR_HIDE {
                self.cursor_shown_at = None;
                if self.hides_cursor() {
                    if let Some(w) = &self.window {
                        w.set_cursor_visible(false);
                    }
                }
            }
        }
        if self.scratch_pending {
            self.start_synthetic_scratch();
        }
        self.platter_poll();
        self.steer();
        if let (Some(t), None) = (self.space_at, self.cue) {
            if now.duration_since(t) >= HOLD && !self.tape.is_empty() {
                self.cue = Some(self.tape_pos);
            }
        }

        if now.duration_since(self.last_reload_check) > Duration::from_millis(300) {
            self.last_reload_check = now;
            if let Some(r) = &mut self.renderer {
                r.check_reload();
            }
        }

        let t_analysis = Instant::now();
        let mut sg_pos: Option<(f64, f64)> = None;
        let mut ov_frac: Option<f32> = None;
        let mut ov_travel = 0.0f32;
        let mut ov_splices: Vec<f32> = Vec::new();
        let mut ov_mark: Option<f32> = None;
        let mut ov_ends: (Option<f32>, Option<f32>) = (None, None);
        let mut ov_bands = false;
        let mut ov_wave = false;
        // Whether the overview has its data for the track (or the strip is
        // drawn empty, waiting).
        let mut ov_data = false;
        // (The waveform's timing marks: see below; none by default.)
        let mut ov_ruler = [-1e9, 0.0, 0.0, 0.0];
        let mut ov_n = 0;
        let mut metro_on = false;
        let mut tape_secs: Option<f64> = None;
        let mut bars_on = false;
        let mut hist_on = false;
        let corr;
        let advanced;
        // (The frame's length, before `dt` is the overview's column.)
        let frame_dt = dt;
        if let Some(player) = &self.player {
            let track = player.track.clone();
            let p_speed = player.speed();
            let p_lifted = player.heads_up();
            // (Across a splice, on into the neighbour, as the speakers go.)
            let (before, after) = player.neighbours();
            // Two rates. `fsr`: the file's own, for tape time (overview,
            // metronome, spectrogram scroll). `sr`: frames per second as
            // heard, the file's rate times the platter's speed; the
            // instruments measure at it, so at +8% they see what the
            // speakers get (see analysis::Audio::rate). While the output is
            // silent they settle on the set speed's clock.
            let fsr = track.sample_rate as f64;
            let speed = if player.output_silent() { self.platter.ratio() * self.speed } else { player.speed().abs().max(audio::QUIET_SPEED) };
            let sr = fsr * speed;
            let backwards = !player.output_silent() && player.speed() < 0.0;
            // Off 1x (or through a resampling device) the playback filter is
            // in the path, and the speakers' band ends where it cuts off.
            let limit = if !player.resampled && speed == 1.0 {
                f64::INFINITY
            } else {
                resample::heard_limit(fsr, player.device_rate as f64, speed)
            };
            // (Before this track's start only on into the one before, as a
            // record pulled back over a splice is.)
            let real = (player.audible_pos() - self.k.sync_ms / 1000.0 * sr).max(player.reach().0);
            tape_secs = Some(real / fsr);
            // The instruments hear what the speakers do. When the output goes
            // silent (paused, or a hand holding the record still), feed them
            // silence on a clock that keeps running, so they settle as after
            // the music stops in a file; when sound returns, pick up from
            // the record's real position without treating it as a seek.
            let (pos, heard_end) = if player.output_silent() {
                let q = self.quiet.get_or_insert((real, real));
                q.1 += dt as f64 * sr;
                (q.1, q.0.floor() as i64)
            } else {
                if self.quiet.take().is_some() {
                    self.rebase(real);
                }
                (real, i64::MAX)
            };
            let heard = analysis::Heard { track: &track, end: heard_end, rate: sr, limit, before: before.as_deref(), after: after.as_deref() };
            // Band focus applies to the left panel and correlation meter too
            // (the stack has no single stereo image, so it shows full range).
            let band = match self.k.band {
                Band::Low => Some(0),
                Band::Mid => Some(1),
                Band::High => Some(2),
                Band::Full | Band::Stack => None,
            };
            let corr_len = (sr * 0.1) as usize;
            let excerpt = band.map(|b| {
                let tau = DELAY_MS[self.k.delay] / 1000.0 * sr;
                // (Covering the frames heard since the last frame, either
                // direction.)
                let back = (pos - self.last_pos).abs().clamp(sr / 60.0, 0.25 * sr).max(corr_len as f64) + tau;
                let xo = self.k.crossover();
                let pad = (0.05 * sr).max(6.0 * sr / xo.low_hz as f64);
                let from = (pos - back - pad).floor() as i64 - 8;
                let to = (pos.max(self.last_pos.min(pos + 0.25 * sr)) + pad).ceil() as i64 + 8;
                let [lo, mid, hi] = analysis::split_bands(&heard, from, to, xo);
                [lo, mid, hi].into_iter().nth(b).unwrap()
            });
            let src: &dyn Frames = match &excerpt {
                Some(e) => e,
                None => &heard,
            };
            advanced = self.trace_beam(src, sr, pos);
            self.spectrum.tilt = TILT[self.k.tilt];
            self.spectrum.smoothing = SMOOTHING[self.k.smoothing];
            self.spectrum.update(&heard, pos, dt);
            corr = analysis::correlation(src, pos, corr_len);
            self.meters.update(&heard, pos, dt);
            // The tape around the needle (for the overview, and for jogs and
            // needle drops across splices): tape time 0 at the anchor
            // track's start, kept while the tape plays on.
            let cur = self.tape_pos;
            let here = (track.frames() as u64, track.sample_rate);
            let slots: Vec<survey::Slot> = match &self.survey {
                Some(sv) => (0..self.tape.len()).map(|i| sv.get(i)).collect(),
                None => Vec::new(),
            };
            let len = |i: usize| {
                if i == cur {
                    return Some(here);
                }
                match slots.get(i) {
                    Some(survey::Slot::Ready { frames, rate, .. }) => Some((*frames, *rate)),
                    _ => None,
                }
            };
            let (anchor, start) = tape_anchor(cur, self.ov_anchor, &len);
            self.ov_anchor = Some(anchor);
            let all = tape_around(cur, start, self.tape.len().max(1), &len, f64::NEG_INFINITY, f64::INFINITY);
            self.ov_tape = Some(OvTape { cur, start, tracks: all.clone() });
            // A splice passing the needle while the tape's wound (an arrow
            // held, or the heads still up through the brake) flashes the
            // matrix, so tracks can be counted by without looking away.
            // From the tape time heard, as the strip's drawn, so it comes
            // on the frame the splice crosses the playhead, either way.
            let tt = start + real / fsr;
            if let Some((a, t0)) = self.splice_seen {
                let near = (tt - t0).abs() <= SPLICE_TRAVEL_S;
                let wound = self.winding.is_some() || p_lifted;
                let (lo, hi) = if tt >= t0 { (t0, tt) } else { (tt, t0) };
                if a == anchor && near && wound && tt != t0 && all.iter().any(|&(i, st, _)| i > 0 && st > lo && st <= hi) {
                    self.splice_at = Some(now);
                }
            }
            self.splice_seen = Some((anchor, tt));
            // The overview's data: the envelope (dots), or the band split
            // (lanes, waveform), each as soon as its stage of the analysis
            // is in (the band split as it goes: it comes in a piece at a
            // time). The strip itself (where the needle is, splices, the
            // tape's ends, the mark, the timing marks) needs none of it:
            // it's drawn from the first frame, the columns empty until
            // their data comes.
            let mode = self.k.overview;
            let ready = self.loudness.clone().filter(|f| mode == OverviewMode::Dots || f.has_bands());
            ov_data = ready.is_some();
            if mode != OverviewMode::Off {
                // Columns anchored to tape time (0 at the anchor track's
                // start), so they run on across splices; "now" sits
                // mid-panel.
                // (The waveform's data comes with the bands'.)
                let bands = matches!(mode, OverviewMode::Bands | OverviewMode::Wave);
                let wave = mode == OverviewMode::Wave;
                // Fewer, longer columns in a small window (same span).
                let n = if wave { self.wave_cols() } else { self.ov_cols(bands) };
                // (Whole seconds, so column edges are exact; see tape_columns.)
                let span_s = OVERVIEW_S[self.k.overview_span] as u32;
                let dt = span_s as f64 / n as f64;
                let t = start + real / fsr;
                let reach = (n / 2 + 3) as f64 * dt;
                let tracks: Vec<_> = all
                    .iter()
                    .filter(|&&(_, s, l)| s <= t + reach && l.map_or(s, |(f, r)| s + f as f64 / r as f64) >= t - reach)
                    .copied()
                    .collect();
                let files: Vec<meters::Spliced> = tracks
                    .iter()
                    .filter_map(|&(i, s, l)| {
                        let (_, rate) = l?;
                        let file: &FileLoudness = if i == cur {
                            ready.as_ref()?
                        } else {
                            match slots.get(i) {
                                Some(survey::Slot::Ready { loud, .. }) if !bands || loud.has_bands() => loud,
                                _ => return None,
                            }
                        };
                        Some(meters::Spliced { start: (s * rate as f64).round() as i64, rate, file })
                    })
                    .collect();
                let k_now = (t / dt).floor();
                let margin = if wave { render::WAVE_MARGIN } else if bands { 0 } else { render::OV_MARGIN };
                let first = k_now - (n / 2) as f64 - 1.0 - margin as f64;
                if wave {
                    meters::wave_columns(&files, span_s, n, first as i64, n + 3 + 2 * margin, &mut self.ov_cols);
                } else {
                    meters::tape_columns(&files, span_s, n, first as i64, n + 3 + 2 * margin, bands, &mut self.ov_cols);
                }
                // The tape's travel over the frame, in columns: from the
                // platter's speed (the mean of the frame's two ends), not
                // the change in position, so a seek or a new anchor never
                // reads as motion. No longer than the cue's: past that
                // (fast wind, a hard throw) the streaks would wash the
                // envelope out to a haze.
                let speed = p_speed;
                let mean = ((speed + self.ov_speed) * 0.5).clamp(-audio::CUE_SPEED, audio::CUE_SPEED);
                ov_travel = (mean * frame_dt as f64 / dt) as f32;
                self.ov_speed = speed;
                // The heads lifted (fast wind): the matrix runs as a
                // ticker. Its lamps stand still and the picture steps
                // through them a column at a time, the tape placed at the
                // start of the column it's in (splices, ends and mark
                // with it), so nothing on the glass moves and nothing
                // strobes; and it reads as what it is, the tape off the
                // heads, going by too fast to hear.
                let t = if p_lifted && !bands {
                    ov_travel = 0.0;
                    k_now * dt
                } else {
                    t
                };
                // Splices (every track's start but the tape's first), in
                // columns from the needle.
                ov_splices = tracks
                    .iter()
                    .filter(|&&(i, s, _)| i > 0 && ((s - t) / dt).abs() < (n / 2 + 1) as f64)
                    .map(|&(_, s, _)| ((s - t) / dt) as f32)
                    .collect();
                // The waveform's timing marks count from each track's own
                // start: where the track at the strip's left edge began, in
                // columns from the needle (the shader takes the splices
                // from there on). In the leader, before the tape's head,
                // none.
                if wave {
                    let left = t - (n / 2 + 2) as f64 * dt;
                    let start = all.iter().filter(|&&(_, s, _)| s <= left).last().map(|&(_, s, _)| ((s - t) / dt) as f32);
                    let [tick, long] = WAVE_TICK_S[self.k.overview_span];
                    ov_ruler = [start.unwrap_or(-1e9), dt as f32, tick, long];
                }
                // The mark, in columns from the needle, where it's on the
                // panel (its track's place on the tape known).
                // The tape's head and tail (the first track's start, the
                // last one's end), once the survey has placed them.
                let on_panel = |at: f64| {
                    let c = (at - t) / dt;
                    (c.abs() < (n / 2 + 4) as f64).then_some(c as f32)
                };
                let last = self.tape.len().saturating_sub(1);
                ov_ends = (
                    all.iter().find(|&&(i, ..)| i == 0).and_then(|&(_, s, _)| on_panel(s)),
                    all.iter().find(|&&(i, ..)| i == last).and_then(|&(_, s, l)| l.and_then(|(f, r)| on_panel(s + f as f64 / r as f64))),
                );
                ov_mark = self.mark.and_then(|(mi, mf)| {
                    let &(_, s, l) = all.iter().find(|&&(i, ..)| i == mi)?;
                    let (_, rate) = l?;
                    let c = (s + mf / rate as f64 - t) / dt;
                    (c.abs() < (n / 2 + 1) as f64).then_some(c as f32)
                });
                ov_frac = Some((t / dt - k_now) as f32);
                ov_bands = bands;
                ov_wave = mode == OverviewMode::Wave;
                ov_n = n;
            }
            if self.k.metronome {
                let beat = self.tempo.as_ref().and_then(|t| t.1.as_ref()).map(|m| (m.beat_at(real / fsr), m.focus_at(real / fsr)));
                self.metro.update(beat, dt);
                metro_on = true;
            }
            if self.k.right == RightPanel::Spectrogram && self.k.layout != LayoutMode::Gonio {
                self.sg.update(&track, sr, limit, real, SPAN_S[self.k.span], TILT[self.k.tilt]);
                sg_pos = Some((real, fsr));
            }
            if self.k.left == LeftPanel::Histogram && self.k.layout != LayoutMode::Right {
                let scale = self.k.hist_scale;
                if let Some(w) = HIST_WINDOW_S.get(self.k.hist_window) {
                    // "Last w s" heard: w x the set speed of tape.
                    self.hist_roll.update(&track, real, *w * self.platter.ratio() * self.speed, scale);
                    self.hist_roll.hist.densities(&mut self.hist_rows);
                    self.hist_caption = format!("last {w} s");
                    hist_on = true;
                } else if let Some(h) = self.loudness.as_deref().and_then(|f| f.hist.as_ref()) {
                    h[(scale == hist::Scale::Log) as usize].densities(&mut self.hist_rows);
                    self.hist_caption = "whole file".into();
                    hist_on = true;
                }
            }
            if self.k.right == RightPanel::Bars && self.k.layout != LayoutMode::Gonio {
                self.rta.update(&heard, pos, dt, self.k.bars_res, self.k.bars_response);
                self.rta_cols.clear();
                for i in 0..self.rta.level.len() {
                    self.rta_cols.push([self.rta.level[i], self.rta.peak[i], self.rta.pan[i], 0.0]);
                }
                bars_on = true;
            }
            if self.k.right == RightPanel::Scope && self.k.layout != LayoutMode::Gonio {
                let span = TIMEBASE_MS[self.k.timebase] / 1000.0 * sr;
                let n = ((span * 2.0) as usize).clamp(1024, render::WAVE_MAX_POINTS);
                let params = ScopeParams {
                    span,
                    points: n,
                    trigger: self.k.trigger,
                    lanes: self.k.lanes,
                    band: self.k.band,
                    crossover: self.k.crossover(),
                    acquisition: self.k.acquisition,
                    depth: DEPTH[self.k.depth],
                };
                // Running backwards, the scope sees the sound in the order
                // it's heard: mirrored about where the reverse began.
                if backwards {
                    let pivot = *self.mirror.get_or_insert(pos.round() as i64);
                    let m = analysis::Mirrored { src: &heard, pivot };
                    self.scope.update(&m, 2.0 * pivot as f64 - pos, &params);
                } else {
                    self.mirror = None;
                    self.scope.update(&heard, pos, &params);
                }
            }
        } else {
            // No tape in the deck (or one still being read): the instruments
            // are on, and the head reads nothing. Feed them silence on a
            // running clock, as a paused deck does, so each shows what it
            // shows with its input unplugged: the beam parked at the centre,
            // the scope sweeping a flat line, the analyzers at their floor.
            // (Instruments that need a file to say anything stay empty.)
            let sr = COLD_RATE;
            let q = self.quiet.get_or_insert((0.0, 0.0));
            q.1 += dt as f64 * sr;
            let pos = q.1;
            let heard = analysis::Heard { track: &*COLD_TRACK, end: i64::MIN, rate: sr, limit: f64::INFINITY, before: None, after: None };
            advanced = self.trace_beam(&heard, sr, pos);
            self.spectrum.tilt = TILT[self.k.tilt];
            self.spectrum.smoothing = SMOOTHING[self.k.smoothing];
            self.spectrum.update(&heard, pos, dt);
            corr = analysis::correlation(&heard, pos, (sr * 0.1) as usize);
            self.meters.update(&heard, pos, dt);
            if self.k.right == RightPanel::Bars && self.k.layout != LayoutMode::Gonio {
                self.rta.update(&heard, pos, dt, self.k.bars_res, self.k.bars_response);
                self.rta_cols.clear();
                for i in 0..self.rta.level.len() {
                    self.rta_cols.push([self.rta.level[i], self.rta.peak[i], self.rta.pan[i], 0.0]);
                }
                bars_on = true;
            }
            if self.k.right == RightPanel::Scope && self.k.layout != LayoutMode::Gonio {
                let span = TIMEBASE_MS[self.k.timebase] / 1000.0 * sr;
                let n = ((span * 2.0) as usize).clamp(1024, render::WAVE_MAX_POINTS);
                let params = ScopeParams {
                    span,
                    points: n,
                    trigger: self.k.trigger,
                    lanes: self.k.lanes,
                    band: self.k.band,
                    crossover: self.k.crossover(),
                    acquisition: self.k.acquisition,
                    depth: DEPTH[self.k.depth],
                };
                self.mirror = None;
                self.scope.update(&heard, pos, &params);
            }
            // The spectrogram is drawn in tape time around the needle, and
            // with no tape the tape doesn't move: it stands still, silent,
            // as a stopped tape's does.
            if self.k.right == RightPanel::Spectrogram && self.k.layout != LayoutMode::Gonio {
                self.sg.update(&COLD_TRACK, sr, f64::INFINITY, 0.0, SPAN_S[self.k.span], TILT[self.k.tilt]);
                sg_pos = Some((0.0, sr));
            }
            // The histogram counts what the head has read around the needle
            // (or the whole file): with no tape, nothing; its graticule
            // stands empty.
            if self.k.left == LeftPanel::Histogram && self.k.layout != LayoutMode::Right {
                self.hist_rows.clear();
                self.hist_rows.resize(hist::ROWS, [0.0; 2]);
                self.hist_caption = match HIST_WINDOW_S.get(self.k.hist_window) {
                    Some(w) => format!("last {w} s"),
                    None => "whole file".into(),
                };
                hist_on = true;
            }
        }
        // Nothing playing yet (no tape, or one still being read): the bars and
        // the overview stand cold, as hardware does before a signal, rather
        // than leaving their panels empty: dark segments, unlit dots.
        if !bars_on && self.k.right == RightPanel::Bars && self.k.layout != LayoutMode::Gonio {
            self.rta_cols.clear();
            self.rta_cols.resize(rta::bands(self.k.bars_res).len(), [rta::SILENT_DB, rta::SILENT_DB, 0.0, 0.0]);
            bars_on = true;
        }
        if ov_frac.is_none() && self.k.overview != OverviewMode::Off {
            let bands = matches!(self.k.overview, OverviewMode::Bands | OverviewMode::Wave);
            let wave = self.k.overview == OverviewMode::Wave;
            let n = if wave { self.wave_cols() } else { self.ov_cols(bands) };
            self.ov_cols.clear();
            let len = if wave { 2 * (n + 3 + 2 * render::WAVE_MARGIN) } else { n + 3 + if bands { 0 } else { 2 * render::OV_MARGIN } };
            self.ov_cols.resize(len, [0.0; 4]);
            ov_frac = Some(0.0);
            ov_bands = bands;
            ov_wave = self.k.overview == OverviewMode::Wave;
            ov_n = n;
        }
        // The overview warms up (OV_WARM_S) when its data arrives after it
        // stood cold; data already in hand (a gapless next track, a mode
        // switch) shows at once.
        let ov_waiting = !ov_data;
        if ov_waiting {
            self.ov_warm = None;
        } else if self.ov_was_cold {
            self.ov_warm = Some(now);
        }
        self.ov_was_cold = ov_waiting;
        if self.drop_hold {
            self.dropped_at = Some(now);
        }
        let latch = self.dropped_at.and_then(|t| latch_at(now.duration_since(t).as_secs_f32()));
        if latch.is_none() {
            self.dropped_at = None;
        }
        let eject = self.ejected_at.and_then(|t| eject_at(now.duration_since(t).as_secs_f32()));
        if eject.is_none() {
            self.ejected_at = None;
        }
        // (A tape dropped straight after an eject takes over: its latch.)
        let latch = latch.or(eject).unwrap_or(0.0);
        let splice = self.splice_at.and_then(|t| splice_flash_at(now.duration_since(t).as_secs_f32()));
        if splice.is_none() {
            self.splice_at = None;
        }
        // (The matrix alone: the card has the track's number for a look.)
        let ov_latch = latch.max(splice.unwrap_or(0.0));

        let tau = if self.drag_over { DRAG_GLOW_IN_S } else { DRAG_GLOW_OUT_S };
        self.drag_glow += (self.drag_over as u32 as f32 - self.drag_glow) * (1.0 - (-dt / tau).exp());
        let unlit = if self.player.is_some() { UNLIT_LOADED } else { UNLIT_COLD };
        self.unlit += (unlit - self.unlit) * (1.0 - (-dt / UNLIT_TAU_S).exp());
        let x = self.ov_warm.map_or(1.0, |t| (now.duration_since(t).as_secs_f32() / OV_WARM_S).min(1.0));
        let ov_warm = x * x * (3.0 - 2.0 * x);
        // An empty deck (nothing in it, nothing on its way) runs the dot
        // matrix's lamp test, a moment after it stands empty: on and
        // waiting for a tape. A tape played out stays in, and dark.
        // When a tape goes in, it powers down: the lamp fades as the
        // supply drains and the scan coasts to a stop, filling the moment
        // until the tape's own data comes up.
        let clock = |t: Instant| if now >= t { now.duration_since(t).as_secs_f32() } else { -t.duration_since(now).as_secs_f32() };
        let empty = self.player.is_none() && self.loading.is_none() && self.drops.is_empty() && self.tape_rx.is_none();
        if self.trim_at.is_some_and(|t| now >= t) {
            self.trim_at = None;
            trim_heap();
        }
        if empty {
            if self.lamp_test.is_none() || self.lamp_off.is_some() {
                self.lamp_test = Some(now + Duration::from_secs_f32(LAMP_TEST_AFTER_S));
                self.lamp_off = None;
                // A fresh shuffle each time (the clock's nanoseconds, mixed).
                let ns = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
                self.lamp_seed = (ns.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as u32;
            }
        } else if let (Some(t), None) = (self.lamp_test, self.lamp_off) {
            // (Not yet begun: nothing to power down.)
            if clock(t) > 0.0 { self.lamp_off = Some((now, clock(t))) } else { self.lamp_test = None }
        }
        let lamp = match (self.lamp_test, self.lamp_off) {
            (Some(t), None) => Some((clock(t), 1.0)),
            (Some(_), Some((at, t0))) => {
                let d = now.duration_since(at).as_secs_f32();
                let level = (-d / LAMP_DOWN_S).exp();
                if level < 0.01 {
                    self.lamp_test = None;
                    self.lamp_off = None;
                    None
                } else {
                    Some((t0 + LAMP_COAST_S * (1.0 - (-d / LAMP_COAST_S).exp()), level))
                }
            }
            _ => None,
        };
        let lamp_test = lamp.filter(|_| !ov_bands);
        for (c, (cur, pk)) in
            self.spec_cols.iter_mut().zip(self.spectrum.current.iter().zip(&self.spectrum.peak))
        {
            *c = [*cur, *pk];
        }

        self.tape_secs = tape_secs;
        self.strobe.update(now, tape_secs, self.platter.ratio());
        // The pitch readout beside it: the set speed, as a turntable's,
        // under the platter's when that's not normal ("½" over "−0.5%",
        // as the card's captions sit over their values).
        let strobe_label = {
            let pct = ((self.speed - 1.0) * 1000.0).round() / 10.0;
            let num = if pct == 0.0 { "0.0%".to_string() } else { format!("{}{:.1}%", if pct > 0.0 { "+" } else { "\u{2212}" }, pct.abs()) };
            if let Some(m) = self.platter.mark() {
                let num = if self.reverse { format!("\u{25c0} {num}") } else { num };
                format!("{m}\n{num}")
            } else if self.reverse {
                format!("\u{25c0} {num}")
            } else {
                num
            }
        };
        let gsig = (self.k.left, self.k.delay, self.k.band, self.k.zoom);
        if self.gonio_sig != Some(gsig) {
            self.gonio_sig = Some(gsig);
            self.clear_gonio = true;
            self.last_pt = None;
        }
        if now.duration_since(self.readouts_at) > Duration::from_millis(125) || self.readouts.is_empty() {
            self.readouts_at = now;
            self.readouts = self.readout_rows();
        }
        if self.k.card && now.duration_since(self.hw_at) > Duration::from_secs(1) {
            self.hw_at = now;
            self.hw = audio::running_hw_streams();
        }
        if let (true, Some(p)) = (self.k.card, &self.player) {
            let t = &p.track;
            let i = &t.info;
            let stem = std::path::Path::new(&t.name).file_stem().map_or(t.name.clone(), |s| s.to_string_lossy().into_owned());
            let title = i.display_title(&stem);
            self.card_title = if self.kept { format!("\u{25c6}  {title}") } else { title };
            let pos = (p.audible_pos() / t.sample_rate as f64).clamp(0.0, t.duration_secs());
            self.card_more = self.tape_pos + 1 < self.tape.len();
            let lens: Vec<Option<f64>> = self.tape.iter().map(|e| e.secs).collect();
            self.card_tape = tape_played(&lens, self.tape_pos, pos, t.duration_secs());
            self.card_fields = vec![
                ("FORMAT".into(), format!("{} \u{00b7} {}", i.container, i.encoding())),
                ("RATE".into(), card::rate(t.sample_rate)),
                ("CHANNELS".into(), i.channel_name()),
                ("OUTPUT".into(), {
                    let out = card::output(&self.hw, t.sample_rate, p.resampled, self.speed, self.reverse, self.platter.name());
                    // (A mono file is mono either way.)
                    if self.mono && i.channels > 1 { out + " \u{00b7} mono" } else { out }
                }),
                ("LEVEL".into(), self.level().1),
                ("TEMPO".into(), self.tempo.as_ref().map_or("\u{00b7}\u{00b7}\u{00b7}".into(), |r| r.0.text())),
                ("TIME".into(), card::counter(pos, t.duration_secs())),
            ];
            // An MP3's encoder, as its info tag says, beside the format.
            if let Some(e) = &i.encoder {
                self.card_fields.insert(1, ("ENCODER".into(), e.text()));
            }
            self.card_file_fields = if i.encoder.is_some() { 4 } else { 3 };
            if let Some(v) = self.mark_text() {
                self.card_fields.push(("MARK".into(), v));
            }
        } else if self.k.card {
            // No tape in the deck: the card says so, and what it takes. While
            // a drop is being read, it says that instead.
            self.card_more = false;
            self.card_tape = None;
            let reading = !self.drops.is_empty() || self.tape_rx.is_some() || self.loading.is_some();
            if reading {
                self.card_title = "LOADING".into();
                self.card_fields = vec![("TAPE".into(), "reading\u{2026}".into())];
                self.card_file_fields = 1;
            } else {
                // What it takes, and where its manual is: a legend, as on a
                // deck's lid, gone when the card becomes a tape's.
                self.card_title = "NO TAPE".into();
                self.card_fields = vec![
                    ("LOAD".into(), "drop audio, a folder or a playlist".into()),
                    ("HELP".into(), "i".into()),
                ];
                self.card_file_fields = 1;
            }
        }
        if self.k.card {
            let playing = self.player.as_ref().is_some_and(|p| p.is_playing());
            if let Some((text, at)) = &self.notice {
                if !playing || at.elapsed() < Duration::from_secs(15) {
                    self.card_fields.push(("NOTE".into(), text.clone()));
                }
            }
        }
        self.sync_help();
        let sig = (self.k.layout, self.k.lanes, self.k.band, self.k.zoom, self.k.timebase, self.k.phosphor);
        let clear_scope = self.scope_sig != Some(sig);
        self.scope_sig = Some(sig);
        let params = FrameParams {
            segments: &self.segments,
            decay: advanced.then(|| (-dt / PERSISTENCE[self.k.persistence]).exp()),
            clear_gonio: std::mem::take(&mut self.clear_gonio),
            sigma: 2.5,
            exposure: exposure_of(self.k.bright),
            zoom: ZOOM[self.k.zoom],
            corr,
            spectrum: &self.spec_cols,
            db_range: (analysis::DB_TOP, analysis::DB_BOTTOM),
            f_range: (analysis::F_MIN, analysis::F_MAX),
            grid: self.k.grid,
            unlit: self.unlit,
            layout: self.k.layout,
            compact: self.k.compact,
            case: self.popped.is_some(),
            left: self.k.left,
            right: self.k.right,
            wave: &self.scope.out,
            wave_lanes: self.scope.lanes(),
            wave_gain: ZOOM[self.k.zoom],
            envelope: self.k.acquisition == Acquisition::Envelope,
            phosphor: self.k.phosphor,
            clear_scope,
            mid_side: self.k.lanes != Lanes::LeftRight,
            theme: self.k.theme,
            overview: ov_frac.map(|frac| OverviewView { cols: &self.ov_cols, n: ov_n, frac, travel: ov_travel, bands: ov_bands, wave: ov_wave, ruler: ov_ruler, band_weights: band_weights(self.k.crossover()), warm: ov_warm, lamp_test, lamp_seed: self.lamp_seed, lamp_path: self.lamp_path, hover: self.drag_glow, latch: ov_latch, splices: &ov_splices, mark: ov_mark, head: ov_ends.0, tail: ov_ends.1 }),
            // With no tape the metronome stands cold: unlit dots, its walls
            // and resting ball dark, as the strobe's lamp and the bars are.
            metro: if metro_on {
                Some((&self.metro.cols[..], true))
            } else if self.k.metronome && self.player.is_none() {
                Some((&METRO_COLD[..], false))
            } else {
                None
            },
            lamp_test: lamp,
            // Not in compact mode: the strobe belongs to the full deck.
            strobe: (!self.k.compact)
                .then(|| render::StrobeView { phases: &self.strobe.phases, lamp: self.player.is_some(), label: &strobe_label }),
            art: (self.k.left == LeftPanel::Art && self.k.layout != LayoutMode::Right && !self.k.compact)
                .then(|| render::ArtView {
                    art: self.art.as_ref().and_then(|a| a.as_deref()),
                    pending: self.player.is_none() || self.art.is_none(),
                    album: self.player.as_ref().and_then(|p| p.track.info.album.as_deref()),
                    year: self.player.as_ref().and_then(|p| p.track.info.year),
                }),
            hist: hist_on.then(|| render::HistView {
                scale: self.k.hist_scale,
                rows: &self.hist_rows,
                caption: &self.hist_caption,
            }),
            bars: bars_on.then(|| BarsView { res: self.k.bars_res, bands: &self.rta_cols }),
            scope_text: (self.k.right == RightPanel::Scope && !self.k.compact).then(|| self.scope_readout()),
            card: self.k.card
                .then(|| CardView { title: &self.card_title, fold: self.k.compact.then_some(self.card_file_fields), more: self.card_more, fields: &self.card_fields, tape: self.card_tape, drag: self.drag_glow, latch }),
            spectrogram: sg_pos.map(|(pos, sr)| {
                let (head, frac) = self.sg.head(pos);
                SpectrogramView {
                    uploads: &self.sg.uploads,
                    reset: self.sg.reset,
                    head,
                    frac,
                    span_secs: SPAN_S[self.k.span] as f32,
                    now_secs: (pos / sr) as f32,
                    grid_step: SPAN_GRID_S[self.k.span] as f32,
                }
            }),
            meters: self.k.meters.then(|| {
                let m = &self.meters;
                let f = |x: f64| x as f32;
                MeterView {
                    peak: m.peak.map(f),
                    rms: m.rms.map(f),
                    hold: m.hold.map(f),
                    over: m.over,
                    momentary: m.momentary.map_or(-200.0, f),
                    short_term: m.short_term.map_or(-200.0, f),
                    momentary_max: m.momentary_max.map_or(-200.0, f),
                    readouts: &self.readouts,
                }
            }),
        };
        let analysis_ms = t_analysis.elapsed().as_secs_f32() * 1000.0;
        if let Some(r) = &mut self.renderer {
            r.render(&params);
            self.frames.push(syspane::FrameSample { at: now, dt_ms: frame_ms, analysis_ms, timing: r.timing });
        }
        if let Some((since, n, a, worst)) = &mut self.stats {
            *n += 1;
            *a += analysis_ms;
            *worst = worst.max(dt * 1000.0);
            let el = since.elapsed().as_secs_f32();
            if el >= 2.0 {
                eprintln!(
                    "stats: {:.1} fps, analysis {:.2} ms/frame, worst frame {:.1} ms",
                    *n as f32 / el,
                    *a / *n as f32,
                    *worst
                );
                *since = Instant::now();
                (*n, *a, *worst) = (0, 0.0, 0.0);
            }
        }

        if now.duration_since(self.last_title) > Duration::from_millis(250) {
            self.last_title = now;
            self.update_title();
        }
    }

    /// Write settings once they've been stable for a second (or now, on exit).
    fn autosave(&mut self, now: Instant, force: bool) {
        let text = self.k.to_text();
        if text == self.saved_settings {
            self.settings_changed = None;
            return;
        }
        let since = *self.settings_changed.get_or_insert(now);
        if force || now.duration_since(since) > Duration::from_secs(1) {
            settings::save(&text);
            self.saved_settings = text;
            self.settings_changed = None;
        }
    }

    /// Meter strip readouts. Whole-file figures show "…" until the background
    /// analysis finishes.
    fn readout_rows(&self) -> Vec<(String, String)> {
        let file = self.loudness.as_deref();
        let pending = self.player.is_some() && file.is_none();
        let show = |x: Option<f64>, unit: &str| match x {
            Some(v) => format!("{}{unit}", strip::num(v, 1)),
            None if pending => "…".to_string(),
            None => "—".to_string(),
        };
        let m = &self.meters;
        let tp = file.map(|f| f.true_peak_db);
        let plr = file.and_then(|f| Some(f.true_peak_db - f.integrated?));
        vec![
            ("M".into(), show(m.momentary, "")),
            ("S".into(), show(m.short_term, "")),
            ("I".into(), show(file.and_then(|f| f.integrated), " LUFS")),
            ("LRA".into(), show(file.and_then(|f| f.lra), " LU")),
            ("TP max".into(), show(tp, " dBTP")),
            ("PLR".into(), show(plr, " LU")),
        ]
    }

    fn help_rows(&self) -> Vec<(String, String)> {
        let k = &self.k;
        let on = |b: bool| if b { "on" } else { "off" };
        [
            ("space", "play / pause  (hold: tape; ↑↓ cue, release to drop)".to_string()),
            ("← →", "jog 5 s along the tape  (shift: 30 s); hold: cue / review  (shift: fast wind)".into()),
            ("home", "back to start".into()),
            ("delete", "eject: the tape out, the deck empty".into()),
            ("q Q", format!("mark          {}", self.mark_text().unwrap_or("none  (Q: mark here, q: back to it)".into()))),
            ("mouse", "hold the overview: hand on the record".into()),
            ("", "double-click it: drop the needle there".into()),
            ("", "wheel over it: jog 1 s a notch".into()),
            ("", "right-click it: span, as N".into()),
            (", .", format!("speed         {} {:+.1}%  (< > ±1%, / reverse, ; reset)", if self.reverse { "◀" } else { "▶" }, (self.speed - 1.0) * 100.0)),
            ("'", format!("platter       {}", match self.platter {
                Platter::Normal => "normal",
                Platter::FortyFiveAt33 => "45 at 33  (−25.9%)",
                Platter::Half => "half speed",
            })),
            ("u U", format!("level         {}{}  (U: dim)", if k.level_match { "matched to -18 LUFS" } else { "raw" }, if self.dim { ", dimmed" } else { "" })),
            ("y", format!("output        {}", if self.mono { "mono" } else { "stereo" })),
            ("C", format!("compact       {}", match (k.compact, k.compact_wave) {
                (false, _) => "off",
                (true, false) => "on: bars  (w: waveform)",
                (true, true) => "on: waveform  (w: bars)",
            })),
            ("tab", format!("layout        {}", match k.layout {
                LayoutMode::Both => "both",
                LayoutMode::Gonio => "left only",
                LayoutMode::Right => "right only",
            })),
            ("l", format!("left panel    {}", match k.left {
                LeftPanel::Goniometer => "goniometer",
                LeftPanel::Polar => "polar",
                LeftPanel::Phase => "phase portrait",
                LeftPanel::Histogram => "sample histogram",
                LeftPanel::ReturnMap => "cycle return map",
                LeftPanel::Art => "album art",
            })),
            ("d", if k.left == LeftPanel::Histogram {
                format!("window        {}", HIST_WINDOW_S.get(k.hist_window).map_or("whole file".to_string(), |w| format!("{w} s")))
            } else {
                format!("delay         {} ms", DELAY_MS[k.delay])
            }),
            ("s", format!("hist scale    {}", match k.hist_scale {
                hist::Scale::Linear => "linear",
                hist::Scale::Log => "log (dBFS)",
            })),
            ("w", format!("right panel   {}", match k.right {
                RightPanel::Spectrum => "spectrum",
                RightPanel::Scope => "waveform",
                RightPanel::Spectrogram => "spectrogram",
                RightPanel::Bars => "bars (RTA)",
            })),
            ("", "".into()),
            ("↑ ↓", format!("brightness    {}", stops_text(k.bright))),
            ("p", format!("persistence   {:.0} ms", PERSISTENCE[k.persistence] * 1000.0)),
            ("z", format!("zoom          {}x", ZOOM[k.zoom])),
            ("b", if k.right == RightPanel::Bars {
                format!("bands         {}", match k.bars_res {
                    Resolution::Third => "⅓ octave",
                    Resolution::Octave => "octave",
                })
            } else if k.right == RightPanel::Spectrogram {
                format!("span          {} s", SPAN_S[k.span])
            } else {
                format!("timebase      {} ms", TIMEBASE_MS[k.timebase])
            }),
            ("r", if k.right == RightPanel::Bars {
                format!("response      {}", match k.bars_response {
                    Response::Fast => "fast  125 ms",
                    Response::Slow => "slow  1 s",
                })
            } else {
                format!("trigger       {}", match k.trigger {
                    Trigger::Free => "free-run",
                    Trigger::Trace => "triggered",
                    Trigger::Low => "triggered on the low band",
                })
            }),
            ("a A", format!("acquisition   {}", match k.acquisition {
                Acquisition::Sample => "sample".to_string(),
                Acquisition::Average => format!("average ×{}", DEPTH[k.depth]),
                Acquisition::Envelope => format!("envelope ×{}", DEPTH[k.depth]),
            })),
            ("m", format!("lanes         {}", match k.lanes {
                Lanes::LeftRight => "L / R",
                Lanes::MidSide => "mid / side",
                Lanes::Mono => "mid",
            })),
            ("e", format!("band          {}", match k.band {
                Band::Full => "full range".to_string(),
                Band::Low => format!("low  < {:.0} Hz", k.band_low_hz),
                Band::Mid => format!("mid  {:.0}–{:.0} Hz", k.band_low_hz, k.band_high_hz),
                Band::High => format!("high > {:.0} Hz", k.band_high_hz),
                Band::Stack => "stack  hi / mid / low".to_string(),
            })),
            ("c", format!("phosphor      {}", on(k.phosphor))),
            ("h", format!("theme         {}", k.theme.name())),
            ("v", format!("meters        {}", on(k.meters))),
            ("n N", format!("overview      {}", match k.overview {
                OverviewMode::Off => "off".to_string(),
                m => format!("{} \u{00b7} {} s", m.key(), OVERVIEW_S[k.overview_span]),
            })),
            ("j", format!("file card     {}", on(k.card))),
            ("x", format!("metronome     {}", on(k.metronome))),
            ("k", format!("keep          {}", self.shortlist.file().file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()))),
            ("t", format!("tilt          {} dB/oct", TILT[k.tilt])),
            ("o", format!("smoothing     {}", SMOOTHING_NAME[k.smoothing])),
            ("g", format!("grid          {}", on(k.grid))),
            ("[ ]", format!("sync          {:+.0} ms", k.sync_ms)),
            ("", "".into()),
            ("f", "fullscreen".into()),
            ("F", format!("pop out       {}", on(self.popped.is_some()))),
            ("i", "hide this help".into()),
            ("I", "sys-info: memory, file, audio path, frame timing, GPU".into()),
            ("esc", "quit".into()),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b))
        .collect()
    }

    fn sync_help(&mut self) {
        let want = match self.cue {
            Some(c) => self.tape_rows(c),
            None if self.sys.is_some() => self.sys_rows(),
            None if self.k.help => self.help_rows(),
            None => Vec::new(),
        };
        // The window's height too: a list taller than the window is drawn
        // smaller, to fit (the overlay sits 20 px in from the edges).
        let win_h = self.window.as_ref().map_or(0, |w| w.inner_size().height);
        if want == self.help_shown && win_h == self.help_fit {
            return;
        }
        let px = 14.0 * self.window.as_ref().map_or(1.0, |w| w.scale_factor()) as f32;
        if let Some(r) = &mut self.renderer {
            let img = (!want.is_empty()).then(|| {
                let img = text::rasterize(&want, px);
                let room = win_h.saturating_sub(40) as f32;
                if win_h > 0 && img.height as f32 > room {
                    text::rasterize(&want, (px * room / img.height as f32).floor().max(8.0))
                } else {
                    img
                }
            });
            r.set_overlay(img.as_ref());
        }
        self.help_shown = want;
        self.help_fit = win_h;
    }

    fn update_title(&self) {
        let Some(w) = &self.window else { return };
        let mmss = |s: f64| format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64);
        let title = if let Some(prep) = &self.loading {
            format!("dirge-amp · loading {}…", prep.name)
        } else if let Some(p) = &self.player {
            let sr = p.track.sample_rate as f64;
            format!(
                "dirge-amp · {} · {} / {}{} · sync {:+.0} ms · persist {:.0} ms · {}",
                p.track.name,
                mmss(p.audible_pos() / sr),
                mmss(p.track.duration_secs()),
                if p.is_playing() { "" } else { " (paused)" },
                self.k.sync_ms,
                PERSISTENCE[self.k.persistence] * 1000.0,
                match self.k.right {
                    RightPanel::Spectrum => format!(
                        "spectrum · tilt {} dB/oct · smooth {}",
                        TILT[self.k.tilt],
                        SMOOTHING_NAME[self.k.smoothing]
                    ),
                    RightPanel::Scope => format!(
                        "scope {} ms/div · {}",
                        TIMEBASE_MS[self.k.timebase] / 10.0,
                        match self.k.trigger {
                            Trigger::Free => "free-run",
                            Trigger::Trace => "triggered",
                            Trigger::Low => "triggered on the low band",
                        }
                    ),
                    RightPanel::Spectrogram => format!(
                        "spectrogram {} s · tilt {} dB/oct",
                        SPAN_S[self.k.span],
                        TILT[self.k.tilt]
                    ),
                    RightPanel::Bars => format!(
                        "bars {} · {}",
                        match self.k.bars_res {
                            Resolution::Third => "1/3 octave",
                            Resolution::Octave => "octave",
                        },
                        match self.k.bars_response {
                            Response::Fast => "fast",
                            Response::Slow => "slow",
                        }
                    ),
                },
            )
        } else {
            "dirge-amp · drop an audio file here".into()
        };
        w.set_title(&title);
    }
}

impl ApplicationHandler<remote::Open> for App {
    /// A later launch's files (see remote): in they go, as a drop onto the
    /// window, and the deck comes forward (with none, it only comes
    /// forward).
    fn user_event(&mut self, _el: &ActiveEventLoop, open: remote::Open) {
        if let Some(w) = &self.window {
            w.set_minimized(false);
            w.focus_window();
            self.minimized = false;
        }
        if !open.is_empty() {
            let now = Instant::now();
            self.drops.extend(open);
            // (Already gathered: no wait for more files to arrive.)
            self.drop_at = now.checked_sub(Duration::from_millis(150)).unwrap_or(now);
            self.drag_over = false;
            self.drag_glow = 0.0;
            self.dropped_at = Some(now);
        }
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // DIRGE_SIZE=WxH: starting window size (logical px).
        let size = std::env::var("DIRGE_SIZE")
            .ok()
            .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
            // Compact mode (saved from last time) starts small.
            .unwrap_or(if self.k.compact { COMPACT_SIZE } else { START_SIZE });
        let attrs = Window::default_attributes()
            .with_title("dirge-amp")
            .with_window_icon(window_icon())
            .with_inner_size(LogicalSize::new(size.0, size.1))
            // DIRGE_ON_TOP=1: keep the window above others (screenshot tests).
            .with_window_level(if std::env::var_os("DIRGE_ON_TOP").is_some() {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        // Resizing keeps the canvas's shape: no bars to chase away.
        aspect::hold(&window, self.canvas);
        match Renderer::new(window.clone(), self.canvas) {
            Ok(r) => self.renderer = Some(r),
            Err(e) => {
                eprintln!("renderer init failed: {e}");
                el.exit();
                return;
            }
        }
        self.window = Some(window);
        for (k, v) in settings::load() {
            self.k.apply(&k, &v);
        }
        self.saved_settings = self.k.to_text();
        // DIRGE_KEYS runs once the file has loaded (so seeks work), or now if
        // there's no file.
        if let Ok(keys) = std::env::var("DIRGE_KEYS") {
            self.pending_keys = keys.split_whitespace().map(String::from).collect();
            if self.pending_paths.is_empty() {
                self.run_pending_keys();
            }
        }
        self.drops.append(&mut self.pending_paths);
        self.update_title();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(s) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(s.width, s.height);
                }
            }
            WindowEvent::DroppedFile(path) => {
                self.drops.push(path);
                self.drop_at = Instant::now();
                // The tape's in: the hover border gives way to the latch
                // (latch_at).
                self.drag_over = false;
                self.drag_glow = 0.0;
                self.dropped_at = Some(Instant::now());
            }
            // A file held over the window: the card (the tape's label, about
            // to be replaced) lights its border.
            WindowEvent::HoveredFile(_) => self.drag_over = true,
            WindowEvent::HoveredFileCancelled => self.drag_over = false,
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Released && event.logical_key == Key::Named(NamedKey::Space) =>
            {
                self.space_up()
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Released
                    && matches!(event.logical_key, Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)) =>
            {
                self.wind_stop()
            }
            // Losing focus mid-hold would strand the cue (or the hand); drop it.
            WindowEvent::Focused(false) => {
                self.space_at = None;
                self.cue = None;
                self.mouse_up();
                self.wind_stop();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = [position.x as f32, position.y as f32];
                if self.hides_cursor() {
                    if let Some(w) = &self.window {
                        if self.cursor_shown_at.is_none() {
                            w.set_cursor_visible(true);
                        }
                    }
                    self.cursor_shown_at = Some(Instant::now());
                }
                if self.popped.is_some() && self.grab.is_none() {
                    self.edge = self.edge_at();
                }
                self.update_cursor();
                if self.mouse_held() {
                    self.steer();
                }
            }
            // Up (away): back; down: forward. A pixel-scrolling device's
            // travel counts in notches of WHEEL_PX px.
            WindowEvent::MouseWheel { delta, .. } => self.wheel_turned(match delta {
                MouseScrollDelta::LineDelta(_, y) => -y as f64,
                MouseScrollDelta::PixelDelta(p) => {
                    -p.y / (WHEEL_PX * self.window.as_ref().map_or(1.0, |w| w.scale_factor()))
                }
            }),
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => self.span_click(),
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => self.mouse_down(),
                ElementState::Released => self.mouse_up(),
            },
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(&event, el)
            }
            WindowEvent::RedrawRequested => self.frame(),
            _ => {}
        }
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.autosave(Instant::now(), true);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(w) = self.window.clone() else { return };
        let now = Instant::now();
        if now.duration_since(self.minimized_at) >= MINIMIZED_CHECK {
            self.minimized_at = now;
            self.minimized = w.is_minimized().unwrap_or(false);
        }
        if self.minimized {
            // Drawing is what paces frames (the display's refresh); without
            // it, tick on a timer instead.
            if now >= self.idle_next {
                self.idle_next = now + IDLE_TICK;
                self.frame();
            }
            el.set_control_flow(ControlFlow::WaitUntil(self.idle_next.min(self.minimized_at + MINIMIZED_CHECK)));
        } else {
            el.set_control_flow(ControlFlow::Poll);
            w.request_redraw();
        }
    }
}

/// The event loop, on X11 wherever there's an X display, Wayland desktops
/// included (through XWayland, which every one of them runs): winit's own
/// Wayland backend takes no dropped files (as of 0.30), and a deck you
/// can't drop a tape on isn't this deck. XWayland carries drags from
/// Wayland apps (the file manager) to X11 windows. X11 also keeps the
/// pop-out's place on top. DIRGE_WAYLAND=1 runs natively on Wayland
/// anyway (no drops: Open With and the command line still load tapes).
fn event_loop() -> EventLoop<remote::Open> {
    let mut b = EventLoop::<remote::Open>::with_user_event();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::platform::x11::EventLoopBuilderExtX11;
        let native = std::env::var_os("DIRGE_WAYLAND").is_some_and(|v| v != "0");
        let x = std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
        if x && !native {
            b.with_x11();
        }
    }
    b.build().expect("event loop")
}

/// The window's icon (the taskbar's, the window switcher's): the same
/// picture as the desktop menu's (packaging/).
fn window_icon() -> Option<winit::window::Icon> {
    let img = image::load_from_memory(include_bytes!("../packaging/dirge-amp.png")).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    winit::window::Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// One line per file: pulse, precision, clarity, strong metrical levels and
/// local-map summary (for `--tempo`).
fn tempo_report(path: &std::path::Path) {
    let t = Instant::now();
    let track = match audio::decode(path) {
        Ok(t) => t,
        Err(e) => return eprintln!("{}: {e}", path.display()),
    };
    let o = tempo::onsets(&track);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(a) = tempo::analyze(&o) else { return println!("{name}\ttoo short") };
    println!(
        "{name:.28}\t{:>16}\t{:.3} ±{:.3} {}\tcov {:.0}% iqr {:.2}% clar {:.1}\talt {}\t{:.1}s",
        tempo::reading(&a).text(),
        a.bpm,
        a.se,
        if a.coherent { "grid" } else { "local" },
        a.coverage * 100.0,
        a.spread / a.bpm * 100.0,
        a.clarity,
        a.alt.map(|(b, s)| format!("{:.2}@{s:.2}", tempo::fold(b))).unwrap_or_default(),
        t.elapsed().as_secs_f32()
    );
    if std::env::var_os("TEMPO_LOCAL").is_some() {
        for l in &a.local {
            println!("  {:6.1}s {:7.2} {:5.1} {}", l.t, l.bpm, l.clarity, "#".repeat((l.clarity * 4.0) as usize));
        }
        if let Some(m) = tempo::beat_map(&o, &a, &tempo::reading(&a)) {
            let f: Vec<String> = a.local.iter().map(|l| format!("{:.0}", m.focus_at(l.t) * 9.0)).collect();
            println!("  focus (0-9) {}", f.join(""));
        }
        println!("  sections {:?}", a.sections.iter().map(|b| format!("{b:.3}")).collect::<Vec<_>>());
    }
}

fn main() {
    let mut canvas = (3840, 2160);
    let mut paths = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--canvas" => {
                let v = args.next().unwrap_or_default();
                let parsed = v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                match parsed {
                    Some(c) => canvas = c,
                    None => {
                        eprintln!("--canvas expects WIDTHxHEIGHT, e.g. 3840x2160");
                        std::process::exit(2);
                    }
                }
            }
            "--varispeed-test" => {
                // Dev tool: do the instruments show what the speakers get at
                // a held speed? Optional FILE adds music to the tone chord.
                let f = args.next().map(PathBuf::from);
                varispeed_test::run(f.as_deref());
                return;
            }
            "--resample-test" => {
                // Dev tool: measure the playback interpolator, then exit.
                resample_test::run();
                return;
            }
            "--tempo" => {
                // Dev tool: print the tempo analysis of each file, then exit.
                for f in args.by_ref() {
                    tempo_report(std::path::Path::new(&f));
                }
                return;
            }
            "-h" | "--help" => {
                print!("{HELP}\nusage: dirge-amp [--canvas WxH] [FILE|FOLDER...]\n");
                return;
            }
            _ => paths.push(PathBuf::from(a)),
        }
    }
    // One deck: a deck already running takes these files (or comes
    // forward), and this launch is done.
    let launch = remote::launch(&paths);
    if let remote::Launch::HandedOver = launch {
        eprintln!("dirge-amp: handed to the deck already running");
        return;
    }
    eprint!("{HELP}");
    let el = event_loop();
    el.set_control_flow(ControlFlow::Poll);
    // (Listening until the deck closes; the socket goes with it.)
    let _served = match launch {
        remote::Launch::Deck(l) => {
            let proxy = el.create_proxy();
            Some(l.serve(move |open| {
                let _ = proxy.send_event(open);
            }))
        }
        _ => None,
    };
    let mut app = App::new(canvas, paths);
    el.run_app(&mut app).expect("run");
}

#[cfg(test)]
mod heading_tests {
    use super::*;

    #[test]
    fn one_album_or_nothing() {
        let a = |ar: Option<&'static str>, al: Option<&'static str>| (ar, al);
        assert_eq!(tape_heading(&[a(Some("Tom Waits"), Some("Rain Dogs")), a(Some("Tom Waits"), Some("Rain Dogs"))]).as_deref(), Some("Tom Waits \u{2014} Rain Dogs"));
        // A compilation: one album, many artists.
        assert_eq!(tape_heading(&[a(Some("A"), Some("Comp")), a(Some("B"), Some("Comp"))]).as_deref(), Some("Comp"));
        // Any doubt: nothing.
        assert_eq!(tape_heading(&[a(Some("A"), Some("X")), a(Some("A"), Some("Y"))]), None);
        assert_eq!(tape_heading(&[a(Some("A"), Some("X")), a(Some("A"), None)]), None);
        assert_eq!(tape_heading(&[a(Some("A"), None)]), None);
        assert_eq!(tape_heading(&[]), None);
    }
}

#[cfg(test)]
mod latch_tests {
    use super::*;

    #[test]
    fn latch_blinks() {
        assert_eq!(latch_at(0.0), Some(1.0));
        assert_eq!(latch_at(0.05), Some(1.0));
        assert_eq!(latch_at(0.08), Some(0.0)); // the dark beat: still on
        assert_eq!(latch_at(0.12), Some(1.0));
        assert_eq!(latch_at(0.17), Some(1.0));
        let fall = latch_at(0.25).unwrap();
        assert!(fall > 0.05 && fall < 0.5);
        assert_eq!(latch_at(0.6), None);
        // The eject: one flash, then a fall, no dark beat.
        assert_eq!(eject_at(0.0), Some(1.0));
        assert_eq!(eject_at(0.05), Some(1.0));
        let a = eject_at(0.1).unwrap();
        let b = eject_at(0.3).unwrap();
        assert!(a < 1.0 && b < a && b > 0.1);
        assert_eq!(eject_at(0.7), None);
    }
}

#[cfg(test)]
mod tape_layout_tests {
    use super::tape_played;

    /// Whole tape by time: halfway through a 4-minute track after a 2-minute
    /// one is 4/6 = 2/3 of a 6-minute tape; any unknown length hides it; a
    /// lone file is its own tape.
    #[test]
    fn take_up_reel() {
        let lens = [Some(120.0), Some(240.0)];
        let p = tape_played(&lens, 1, 120.0, 240.0).unwrap();
        assert!((p - 2.0 / 3.0).abs() < 1e-6, "{p}");
        assert_eq!(tape_played(&lens, 0, 0.0, 120.0), Some(0.0));
        assert_eq!(tape_played(&lens, 1, 999.0, 240.0), Some(1.0));
        assert_eq!(tape_played(&[Some(120.0), None], 0, 60.0, 120.0), None);
        assert_eq!(tape_played(&[], 0, 30.0, 120.0), Some(0.25));
    }
}

#[cfg(test)]
mod tape_tests {
    use super::*;

    /// 10 s, 20 s, unknown, 5 s (at 1 Hz "rates", for round numbers).
    fn len(i: usize) -> Option<(u64, u32)> {
        [Some((10, 1)), Some((20, 1)), None, Some((5, 1))][i]
    }

    #[test]
    fn anchored_while_the_lengths_are_known() {
        // From the anchor forward and back.
        assert_eq!(tape_anchor(1, Some(0), &len), (0, 10.0));
        assert_eq!(tape_anchor(0, Some(1), &len), (1, -10.0));
        assert_eq!(tape_anchor(1, None, &len), (1, 0.0));
        // Past an unknown length: the playing track becomes the anchor.
        assert_eq!(tape_anchor(3, Some(0), &len), (3, 0.0));
    }

    #[test]
    fn tracks_around_the_needle() {
        // Track 1 (10-30 s on the tape): all of 0 behind, 2's start ahead
        // (its length unknown, so nothing past it).
        let t = tape_around(1, 10.0, 4, &len, -100.0, 100.0);
        assert_eq!(t, vec![(0, 0.0, Some((10, 1))), (1, 10.0, Some((20, 1))), (2, 30.0, None)]);
        // Only what reaches into the window.
        let t = tape_around(1, 10.0, 4, &len, 12.0, 25.0);
        assert_eq!(t, vec![(1, 10.0, Some((20, 1)))]);
        let t = tape_around(1, 10.0, 4, &len, 9.0, 30.0);
        assert_eq!(t, vec![(0, 0.0, Some((10, 1))), (1, 10.0, Some((20, 1))), (2, 30.0, None)]);
    }
}

#[cfg(test)]
mod strobe_tests {
    use super::*;

    /// Drift of the strobe's dot pairs (pairs per second, wrapped to the
    /// nearest whole pair each frame) for a platter at `speed`, read on the
    /// row for `row` x, over 2 s at 60 fps.
    fn drift(speed: f64, row: f64) -> f64 {
        let mut s = Strobe::default();
        let t0 = Instant::now();
        let mut first = None;
        let mut total = 0.0;
        let mut prev: Option<f32> = None;
        for f in 0..=120 {
            let t = f as f64 / 60.0;
            s.update(t0 + Duration::from_secs_f64(t), Some(10.0 + speed * t), row);
            let ph = *s.phases.last().unwrap();
            if let Some(p) = prev {
                let d = (ph - p + 0.5).rem_euclid(1.0) - 0.5;
                total += d as f64;
            }
            first.get_or_insert(ph);
            prev = Some(ph);
        }
        total / 2.0
    }

    /// Still at 1x, paused and at -1x; 1.2 pairs/s at +1%; -0.12 at -0.1%.
    #[test]
    fn strobe_drifts_with_the_speed() {
        for (speed, want) in [(1.0, 0.0), (0.0, 0.0), (-1.0, 0.0), (1.01, 1.2), (0.999, -0.12)] {
            let d = drift(speed, 1.0);
            assert!((d - want).abs() < 0.02, "speed {speed}: {d:.3} dots/s, want {want}");
        }
    }

    /// Each platter speed stands still on its own row, and drifts there
    /// with the pitch as the normal row does (+1%: 1.2 pairs/s).
    #[test]
    fn strobe_rows_per_platter() {
        for p in [Platter::FortyFiveAt33, Platter::Half] {
            let r = p.ratio();
            for (pitch, want) in [(1.0, 0.0), (1.01, 1.2), (0.999, -0.12), (-1.0, 0.0)] {
                let d = drift(r * pitch, r);
                assert!((d - want).abs() < 0.02, "{p:?} pitch {pitch}: {d:.3} dots/s, want {want}");
            }
            // On the normal row it races (here, past what a strobe can show).
            assert!(drift(r, 1.0).abs() > 0.1, "{p:?} still on the 1x row");
        }
    }
}

#[cfg(test)]
mod brightness_tests {
    use super::*;

    #[test]
    fn brightness_in_stops() {
        let t: Vec<String> = [0, 1, 2, 3, 4, -1, -3, -10, 12].iter().map(|&k| stops_text(k)).collect();
        assert_eq!(t, ["0 stops", "+\u{2153} stop", "+\u{2154} stop", "+1 stop", "+1\u{2153} stops", "\u{2212}\u{2153} stop", "\u{2212}1 stop", "\u{2212}3\u{2153} stops", "+4 stops"]);
        // Three presses, twice the light.
        assert!((exposure_of(3) / exposure_of(0) - 2.0).abs() < 1e-5);
        assert_eq!(exposure_of(0), EXPOSURE);
    }

    #[test]
    fn old_brightness_snaps_to_a_third() {
        let mut k = Knobs::default();
        for (old, thirds) in [("10.0000", 0), ("12.5000", 1), ("0.9000", -10), ("8.0000", -1), ("1e9", BRIGHT_HIGH), ("0.0001", BRIGHT_LOW), ("nan", -1)] {
            k.bright = -1;
            k.apply("brightness", old);
            assert_eq!(k.bright, thirds, "{old}");
        }
        k.apply("brightness_thirds", "-7");
        assert_eq!(k.bright, -7);
        k.apply("brightness_thirds", "99");
        assert_eq!(k.bright, BRIGHT_HIGH);
    }
}

#[cfg(test)]
mod band_weight_tests {
    use super::*;

    /// At the default crossover (246 Hz, 2.5 kHz): the mids about 5 dB up
    /// and the highs about 10, music's 1.5 dB an octave from the low band's
    /// centre (70 Hz) to theirs (782 Hz, 7 kHz).
    #[test]
    fn weights_follow_musics_slope() {
        let w = band_weights(analysis::Crossover { low_hz: 246.0, high_hz: 2484.0 });
        let db = |a: f32| 20.0 * a.log10();
        assert!((db(w[0])).abs() < 1e-4);
        assert!((db(w[1]) - 5.2).abs() < 0.1, "mid {:.2} dB", db(w[1]));
        assert!((db(w[2]) - 10.0).abs() < 0.1, "high {:.2} dB", db(w[2]));
    }
}

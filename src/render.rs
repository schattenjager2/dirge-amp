//! wgpu renderer.
//!
//! Frame structure:
//!   1. Goniometer accumulation texture (persistent, HDR): decay previous
//!      contents, then additively deposit this frame's beam segments.
//!   2. Canvas (fixed resolution, HDR): composite the panels.
//!   3. Present: filter the canvas down to the window, sRGB-encode, dither.
//!
//! Shaders are loaded from `shaders/` at runtime and hot-reloaded on save.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use winit::window::Window;

use crate::strip;
use crate::theme::Theme;

pub const GONIO_SIZE: u32 = 2048;
/// Fraction of the goniometer texture from center to the full-scale diamond tip.
pub const GONIO_SCALE: f32 = 0.47;
/// Polar display: origin height and full-scale radius, as fractions of the panel.
pub const POLAR_ORIGIN_Y: f32 = 0.72;
pub const POLAR_RADIUS: f32 = 0.44;
/// Cycle return map: chart edges as fractions of the panel (x from the left,
/// y from the bottom; the same in gonio.wgsl) and its frequency range.
pub const RMAP_LO: f32 = 0.11;
pub const RMAP_HI: f32 = 0.97;
pub const RMAP_F: (f32, f32) = (20.0, 20_000.0);
pub const MAX_SEGMENTS: usize = 1 << 16;
pub const SPEC_COLS: usize = 1600;
pub const WAVE_MAX_POINTS: usize = 8192;
pub const MAX_WAVE_LANES: usize = 3;
/// Overview waveform: dot columns across the panel width.
pub const OVERVIEW_COLS: usize = 256;
/// Band overview: columns across the panel width.
/// Smallest the file card's values may appear (logical px); in smaller
/// windows the card is drawn larger to keep them there.
const CARD_MIN_PX: f32 = 13.0;
/// Gap the card keeps from the metronome (4K px).
const CARD_CLEAR: f32 = 80.0;
/// Dot displays have a physical dot size: in a small window the overview and
/// metronome keep their dots at least this far apart on screen (logical px),
/// so a smaller window gets fewer dots, not smaller ones. The overview's
/// columns then each cover a longer slice of the same span.
const OVERVIEW_MIN_PITCH: f32 = 5.0;
const BAND_MIN_PITCH: f32 = 2.0;
const METRO_MIN_PITCH: f32 = 4.0;
/// Thinnest overview stroke on screen (logical px).
const OVERVIEW_MIN_LINE: f32 = 1.0;
/// How far outside the card's text its drag border sits (4K px, scaled with
/// the card; less where the card fills its margin, so the frame never meets
/// the panels).
const DRAG_PAD: f32 = 15.0;
/// Bars: smallest segment pitch on screen (logical px).
const BARS_MIN_SEGMENT_PX: f32 = 5.0;
/// Full layout with the overview on: where the panels' band starts, and the
/// band left below it (card and metronome), as fractions of the height. The
/// overview fills the top, OVERVIEW_TOP down to OVERVIEW_GAP above the panels.
const OVERVIEW_BAND: f32 = 0.205;
const BOTTOM_BAND: f32 = 0.13;
const OVERVIEW_TOP: f32 = 0.035;
const OVERVIEW_GAP: f32 = 0.03;
/// Compact mode: smallest the instrument's labels and the card's values may
/// appear (logical px), and the share of the height the overview and (at
/// most) the card take; the instrument has the rest.
const COMPACT_LABEL_PX: f32 = 10.0;
const COMPACT_CARD_PX: f32 = 11.0;
const COMPACT_OVERVIEW: f32 = 0.26;
const COMPACT_CARD: f32 = 0.28;

/// Compact mode's layout: the overview across the top (the platter you
/// touch, at a working size), one instrument, the folded card flush right at
/// the bottom (as large as legibility needs). Canvas px.
struct Compact {
    overview: [f32; 4],
    instrument: [f32; 4],
    card: Option<[f32; 4]>,
    /// Scale for the instrument's labels, so they stay legible small.
    text: f32,
}

pub const BAND_COLS: usize = 1024;
/// The waveform overview's most columns (one a canvas pixel; two vec4s
/// each in the data buffer).
pub const WAVE_COLS: usize = 4096;
/// The waveform's columns run this many past the ones in view at each end,
/// for a frame's travel to read (half the most travel drawn).
pub const WAVE_MARGIN: usize = 32;
/// The dots' columns run this many past the ones in view at each end
/// (OverviewView::cols), for a frame's travel to read (overview.wgsl).
pub const OV_MARGIN: usize = 16;
/// The lamp test's worm slots in the overview's data buffer (vec4s): past
/// the columns, each a header and up to WORM_MAX lamps' steps. Mirrored in
/// overview.wgsl (WORM_AT, WORM_SLOT).
const WORM_AT: usize = 2 * (WAVE_COLS + 3 + 2 * WAVE_MARGIN);
const WORM_MAX: usize = 8192;
const WORM_SLOT: usize = 1 + WORM_MAX / 4;
/// The lamp test's timing and number of paths, as overview.wgsl has them
/// (WALK_ROW_S, WALK_REST_S, PATHS): to tell which round is playing.
const LAMP_ROW_S: f32 = 1.2;
const LAMP_REST_S: f32 = 1.4;
const LAMP_PATHS: i64 = 6;
/// The worm's path number (shelved: played only when held, lamppath:6).
const WORM_PATH: u32 = 6;
/// Waveform scope: full scale as a fraction of each lane's half-height.
pub const WAVE_HEADROOM: f32 = 0.88;
/// The 1-bit theme's pixel: as big as a 1080-line display's (blocks of
/// screen pixels on a sharper one, each wholly on or off), so the dither's
/// grain and the text's legibility are the same on any screen. (Coarser,
/// the card's small text and the overview's dots break up.)
const BITMAP_LINES: f32 = 1080.0;
/// Waveform phosphor: the beam's focus, as its spot's Gaussian sigma in
/// line widths: its full width at half maximum (2.355 sigma) is the
/// vector trace's stroke (two line widths), so the phosphor trace is as
/// sharp, and differs only in what the phosphor adds (brightness from
/// dwell time, and persistence).
const WAVE_SPOT_SIGMA: f32 = 2.0 / 2.355;
/// Waveform phosphor: beam energy per pixel of horizontal sweep.
const WAVE_BEAM_ENERGY: f32 = 0.6;

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The canvas's smooth mask (see Renderer::smooth_view).
const SMOOTH_MASK: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// What a pipeline does with the canvas's smooth mask: draws elsewhere (not a
/// canvas pipeline), leaves it alone, or marks what it draws (text, dots).
/// A two-layer phosphor's slow layer on the album art (P7): the time it
/// takes to fall to a tenth. P7's yellow-green phosphorescence is rated
/// long persistence (over a second); the scope's own persistence setting is
/// a display choice for the traces, far too brief for a picture's ghost.
const ART_AFTERGLOW_TENTH_S: f32 = 1.5;

/// How much of the slow layer's steady glow is left `t` s after its picture
/// went (exponential, through a tenth at ART_AFTERGLOW_TENTH_S).
fn afterglow_left(t: f32) -> f32 {
    (-t * std::f32::consts::LN_10 / ART_AFTERGLOW_TENTH_S).exp()
}

/// How much of it has built up `t` s after its picture went up.
fn afterglow_charge(t: f32) -> f32 {
    1.0 - afterglow_left(t)
}

#[derive(Clone, Copy, PartialEq)]
enum Mask {
    Off,
    Keep,
    Smooth,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Segment {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub e: f32,
    /// Stereo position, -1 (left) to +1 (right), for themes whose hue follows pan.
    pub pan: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    Both,
    Gonio,
    Right,
}

/// What the left-hand panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeftPanel {
    /// Vectorscope: mid vertical, side horizontal.
    Goniometer,
    /// Polar sample: angle = stereo position, radius = level.
    Polar,
    /// Delay embedding: the signal against itself a moment earlier.
    Phase,
    /// Sample histogram: how often each sample value occurs.
    Histogram,
    /// Each waveform cycle's frequency against the next one's.
    ReturnMap,
    /// The track's album art, as it is (see art.rs).
    Art,
}

impl LeftPanel {
    pub const ALL: [LeftPanel; 6] = [
        LeftPanel::Goniometer,
        LeftPanel::Polar,
        LeftPanel::Phase,
        LeftPanel::Histogram,
        LeftPanel::ReturnMap,
        LeftPanel::Art,
    ];

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// What the right-hand panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RightPanel {
    Spectrum,
    Scope,
    Spectrogram,
    /// Fractional-octave band levels (real-time analyzer).
    Bars,
}

impl RightPanel {
    pub const ALL: [RightPanel; 4] =
        [RightPanel::Spectrum, RightPanel::Scope, RightPanel::Spectrogram, RightPanel::Bars];

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// Overview waveform columns for this frame (see meters::FileLoudness::envelope).
/// Sample histogram for this frame (see hist.rs).
pub struct HistView<'a> {
    pub scale: crate::hist::Scale,
    /// Per row: (L, R) fraction of samples.
    pub rows: &'a [[f32; 2]],
    /// What the histogram covers, e.g. "last 2 s" or "whole file".
    pub caption: &'a str,
}

/// Real-time analyzer bands for this frame (see rta.rs).
pub struct BarsView<'a> {
    pub res: crate::rta::Resolution,
    /// Per band: (level dB, peak hold dB, stereo position, 0).
    pub bands: &'a [[f32; 4]],
}

/// The waveform scope's on-screen readout (see labels::build_scope).
#[derive(Debug)]
pub struct ScopeText {
    pub lanes: Vec<String>,
    pub readout: String,
    /// Lanes the trigger watches (marked ▸ at their zero line).
    pub trig: Vec<usize>,
}

/// The file card's content (see card.rs).
pub struct CardView<'a> {
    pub title: &'a str,
    /// Fields folded into two rows, the second from this field (compact
    /// mode).
    pub fold: Option<usize>,
    /// The tape goes on after this track ("[+]").
    pub more: bool,
    /// (caption, value) columns.
    pub fields: &'a [(String, String)],
    /// How much of the tape has played (0-1), by time; None when a track's
    /// length is unknown (the rule then stays plain).
    pub tape: Option<f32>,
    /// A file is being dragged over the window: the card's border glow (0-1).
    pub drag: f32,
    /// A drop just landed: the border's latch (snaps to 1, falls fast).
    pub latch: f32,
}

pub struct OverviewView<'a> {
    /// N + 3 columns starting at (current - N / 2 - 1), where N is
    /// Renderer::overview_cols; for the dots, OV_MARGIN more at each end.
    pub cols: &'a [[f32; 4]],
    /// N: visible columns.
    pub n: usize,
    /// How far "now" is into the current column (0-1).
    pub frac: f32,
    /// How far the tape travels over the frame (columns, +: forward): the
    /// dots are drawn spread along it, as the eye sees them go by.
    pub travel: f32,
    /// Three-band lanes (cols: low, mid, high, has audio) instead of dots.
    pub bands: bool,
    /// The waveform instead (cols: two vec4s a column, meters::wave_columns).
    pub wave: bool,
    /// The waveform's timing marks: where the track at the strip's left
    /// edge started (columns from the needle; -1e9 in the leader), seconds a
    /// column, and the short and long ticks' spacing (s).
    pub ruler: [f32; 4],
    /// The waveform's colour: each band's weight (amplitude) before they
    /// mix (see main's band_weights).
    pub band_weights: [f32; 3],
    /// Splices between tracks in view, in columns from the needle (+:
    /// ahead), each drawn as a hairline (up to OV_SPLICES).
    pub splices: &'a [f32],
    /// The mark (`Q`), in columns from the needle, when it's on the panel.
    pub mark: Option<f32>,
    /// The tape's head and tail (where leader meets the programme), in
    /// columns from the needle, where known and on the panel.
    pub head: Option<f32>,
    pub tail: Option<f32>,
    /// Warm-up, 0-1: the lit dots come up over a moment when the overview's
    /// data first arrives (1 once it's running).
    pub warm: f32,
    /// The lamp test on an empty deck: its clock (s since it began) and
    /// level (1; falling as it powers down when a tape goes in). None: off.
    pub lamp_test: Option<(f32, f32)>,
    /// The lamp test's shuffle (under 2^24: exact as a float).
    pub lamp_seed: u32,
    /// DIRGE_KEYS "lamppath:K": the lamp test held on path K (testing).
    pub lamp_path: Option<u32>,
    /// A file held over the window (0-1, the card's border glow).
    pub hover: f32,
    /// A drop's latch (0-1): the card's frame blink, the same value.
    pub latch: f32,
}

/// Spectrogram state for this frame (see spectrogram.rs).
pub struct SpectrogramView<'a> {
    /// Columns to write: (ring slot, rows of (dB, pan)).
    pub uploads: &'a [(usize, Vec<[f32; 2]>)],
    /// Clear the ring first (after a seek or settings change).
    pub reset: bool,
    pub head: usize,
    pub frac: f32,
    pub span_secs: f32,
    /// Track time at the right edge, and the time grid step, in seconds.
    pub now_secs: f32,
    pub grid_step: f32,
}

impl LayoutMode {
    pub fn next(self) -> Self {
        match self {
            Self::Both => Self::Gonio,
            Self::Gonio => Self::Right,
            Self::Right => Self::Both,
        }
    }
}

pub struct FrameParams<'a> {
    /// Compact mode: overview, one instrument, the folded card.
    pub compact: bool,
    /// The window has no frame (popped out): the canvas's edge is finished
    /// as a case's (Theme::case_edge).
    pub case: bool,
    /// New beam segments, in goniometer texture pixels.
    pub segments: &'a [Segment],
    /// Multiply factor for the accumulation texture; None leaves it untouched
    /// (paused: the image freezes instead of fading).
    pub decay: Option<f32>,
    pub clear_gonio: bool,
    pub sigma: f32,
    pub exposure: f32,
    pub zoom: f32,
    pub corr: f32,
    /// Per column: (current dB, peak dB).
    pub spectrum: &'a [[f32; 2]],
    pub db_range: (f32, f32),
    pub f_range: (f32, f32),
    pub grid: bool,
    /// The dot displays' unlit dots, a fraction of the grid colour (main.rs
    /// UNLIT_COLD / UNLIT_LOADED).
    pub unlit: f32,
    pub layout: LayoutMode,
    pub left: LeftPanel,
    pub right: RightPanel,
    /// Waveform scope, per point and lane (index = point * lanes + lane):
    /// (trace, envelope low, envelope high, 0).
    pub wave: &'a [[f32; 4]],
    /// Number of scope lanes (2, or 3 for the band stack).
    pub wave_lanes: usize,
    pub wave_gain: f32,
    pub envelope: bool,
    /// Draw the waveform trace with the physical beam + persistence.
    pub phosphor: bool,
    pub clear_scope: bool,
    pub mid_side: bool,
    pub theme: Theme,
    /// The meter strip, when shown.
    pub meters: Option<MeterView<'a>>,
    pub spectrogram: Option<SpectrogramView<'a>>,
    pub overview: Option<OverviewView<'a>>,
    /// Metronome columns (see main.rs Metro), drawn in the bottom-left margin,
    /// and whether it's powered (a tape in: its walls stand faintly lit).
    pub metro: Option<(&'a [[f32; 4]], bool)>,
    /// The power-on lamp test's clock and level (see OverviewView), for the
    /// metronome and strobe strips' own quick test; None: off.
    pub lamp_test: Option<(f32, f32)>,
    pub card: Option<CardView<'a>>,
    /// The waveform scope's readout (lane names, settings, trigger lanes).
    pub scope_text: Option<ScopeText>,
    pub bars: Option<BarsView<'a>>,
    pub hist: Option<HistView<'a>>,
    /// Album art pane (left panel): Some when shown; its art, if the track
    /// has any (see art.rs).
    pub art: Option<ArtView<'a>>,
    /// The strobe window under the overview's left end (see main.rs Strobe).
    pub strobe: Option<StrobeView<'a>>,
}

pub struct StrobeView<'a> {
    /// Where the dot pairs stood at each lamp flash this frame (pairs, 0-1).
    pub phases: &'a [f32],
    /// The lamp is on (a tape is in the deck).
    pub lamp: bool,
    /// The pitch readout in the margin beside it ("+0.5%").
    pub label: &'a str,
}

/// Most lamp flashes drawn in one frame.
pub const STROBE_FLASHES: usize = 4;
/// Splices the overview can mark at once (two vec4s in its uniform).
const OV_SPLICES: usize = 8;
/// Dots in the strobe window, and their pitch (4K px; at least
/// STROBE_MIN_PITCH logical px on screen, as the other dot displays).
const STROBE_DOTS: usize = 28;
const STROBE_PITCH: f32 = 14.0;
const STROBE_MIN_PITCH: f32 = 5.0;

pub struct ArtView<'a> {
    pub art: Option<&'a crate::art::Art>,
    /// Still being looked for (the pane stays blank rather than saying
    /// there's none).
    pub pending: bool,
    /// The playing track's album and year (its tags), over the picture's
    /// facts.
    pub album: Option<&'a str>,
    pub year: Option<u32>,
}

/// Live meter values for the strip (dB / LUFS; -200 = no reading).
pub struct MeterView<'a> {
    pub peak: [f32; 2],
    pub rms: [f32; 2],
    pub hold: [f32; 2],
    pub over: [f32; 2],
    pub momentary: f32,
    pub short_term: f32,
    pub momentary_max: f32,
    /// (label, value) rows for the readout block.
    pub readouts: &'a [(String, String)],
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // Safety: only used with #[repr(C)] plain-old-data f32 structs/arrays.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

/// A shader: built into the program, and hot-reloaded from its file in
/// the source tree (`shaders/`) while that's there to edit.
struct Watched {
    path: PathBuf,
    /// The copy built in, used when the source tree isn't on this machine
    /// (a binary moved, installed or packaged).
    builtin: &'static str,
    mtime: Option<SystemTime>,
    loaded: bool,
}

impl Watched {
    fn source(&self) -> Result<String, String> {
        if !self.path.exists() {
            return Ok(self.builtin.to_string());
        }
        std::fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// The shaders, in pipeline order (see Renderer::build), as built in.
const SHADERS: [(&str, &str); 14] = [
    ("beam", include_str!("../shaders/beam.wgsl")),
    ("gonio", include_str!("../shaders/gonio.wgsl")),
    ("spectrum", include_str!("../shaders/spectrum.wgsl")),
    ("present", include_str!("../shaders/present.wgsl")),
    ("wave", include_str!("../shaders/wave.wgsl")),
    ("overlay", include_str!("../shaders/overlay.wgsl")),
    ("common", include_str!("../shaders/common.wgsl")),
    ("meters", include_str!("../shaders/meters.wgsl")),
    ("spectrogram", include_str!("../shaders/spectrogram.wgsl")),
    ("overview", include_str!("../shaders/overview.wgsl")),
    ("card", include_str!("../shaders/card.wgsl")),
    ("bars", include_str!("../shaders/bars.wgsl")),
    ("hist", include_str!("../shaders/hist.wgsl")),
    ("art", include_str!("../shaders/art.wgsl")),
];

#[derive(Default)]
struct Pipelines {
    beam: Option<wgpu::RenderPipeline>,
    decay: Option<wgpu::RenderPipeline>,
    gonio: Option<wgpu::RenderPipeline>,
    spectrum: Option<wgpu::RenderPipeline>,
    present: Option<wgpu::RenderPipeline>,
    wave: Option<wgpu::RenderPipeline>,
    overlay: Option<wgpu::RenderPipeline>,
    meters: Option<wgpu::RenderPipeline>,
    spectrogram: Option<wgpu::RenderPipeline>,
    overview: Option<wgpu::RenderPipeline>,
    card: Option<wgpu::RenderPipeline>,
    bars: Option<wgpu::RenderPipeline>,
    hist: Option<wgpu::RenderPipeline>,
    art: Option<wgpu::RenderPipeline>,
}

/// Where a frame's CPU time went (ms): waiting for the display to give
/// a buffer to draw into, recording and submitting the GPU's work, and
/// handing the finished frame back (which can wait on the display too).
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTiming {
    pub acquire: f32,
    pub encode: f32,
    pub present: f32,
}

pub struct Renderer {
    /// The GPU as its driver describes it.
    pub gpu: wgpu::AdapterInfo,
    /// The last frame's timing.
    pub timing: FrameTiming,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    manual_srgb: bool,
    canvas_size: (u32, u32),
    canvas_view: wgpu::TextureView,
    /// What the 1-bit theme leaves smooth, undithered: text (the text
    /// layers and axis labels) and the dot displays.
    smooth_view: wgpu::TextureView,
    gonio_view: wgpu::TextureView,
    scope_view: wgpu::TextureView,
    instance_buf: wgpu::Buffer,
    scope_instance_buf: wgpu::Buffer,
    scope_segments: Vec<Segment>,
    beam_ubuf: wgpu::Buffer,
    scope_beam_ubuf: wgpu::Buffer,
    gonio_ubuf: wgpu::Buffer,
    spec_ubuf: wgpu::Buffer,
    spec_sbuf: wgpu::Buffer,
    wave_ubuf: wgpu::Buffer,
    wave_sbuf: wgpu::Buffer,
    present_ubuf: wgpu::Buffer,
    overlay_ubuf: wgpu::Buffer,
    theme_ubuf: wgpu::Buffer,
    theme_bg: wgpu::BindGroup,
    meter_ubuf: wgpu::Buffer,
    sg_ubuf: wgpu::Buffer,
    sg_tex: wgpu::Texture,
    sg_bg: wgpu::BindGroup,
    sg_layout: wgpu::PipelineLayout,
    bars_layout: wgpu::PipelineLayout,
    hist_layout: wgpu::PipelineLayout,
    meters_layout: wgpu::PipelineLayout,
    card_layout: wgpu::PipelineLayout,
    sg_blank: Vec<[f32; 2]>,
    label_bgl: wgpu::BindGroupLayout,
    ov_ubuf: wgpu::Buffer,
    ov_sbuf: wgpu::Buffer,
    /// The lamp test's worms: what each slot holds (columns, rows, round,
    /// seed).
    worm_slots: [Option<(usize, usize, i32, u32)>; 2],
    ov_bg: wgpu::BindGroup,
    ov_layout: wgpu::PipelineLayout,
    /// Right-panel axis labels: texture, bind group, and what they were drawn for.
    labels: Option<(wgpu::Texture, wgpu::BindGroup)>,
    labels_key: String,
    /// Meter strip text layer: texture, bind group, and what it was drawn from.
    meter_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    meter_text_key: String,
    card_ubuf: wgpu::Buffer,
    bars_ubuf: wgpu::Buffer,
    bars_sbuf: wgpu::Buffer,
    bars_bg: wgpu::BindGroup,
    hist_ubuf: wgpu::Buffer,
    hist_sbuf: wgpu::Buffer,
    hist_bg: wgpu::BindGroup,
    hist_labels: Option<(wgpu::Texture, wgpu::BindGroup)>,
    hist_labels_key: String,
    /// Album art pane: the picture as drawn (canvas px, sRGB) with its
    /// uniform, what it was drawn for, and the caption text layer.
    art_layout: wgpu::PipelineLayout,
    art_ubuf: wgpu::Buffer,
    art_bgl: wgpu::BindGroupLayout,
    /// The picture shown: its texture, view, and place on the canvas.
    art_cur: Option<(wgpu::Texture, wgpu::TextureView, [f32; 4])>,
    /// The picture it replaced, glowing on in a phosphor's afterglow.
    art_ghost: Option<(wgpu::Texture, wgpu::TextureView, [f32; 4])>,
    /// Bind group over both (a blank texture standing in for no ghost).
    art_bg: Option<wgpu::BindGroup>,
    blank_view: wgpu::TextureView,
    art_key: (usize, u32, u32),
    /// When the picture went up, when it was last drawn, and when the ghost
    /// was left (with its afterglow's level then).
    art_shown_at: Instant,
    art_seen_at: Instant,
    ghost_at: Instant,
    ghost_l0: f32,
    art_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    art_text_ubuf: wgpu::Buffer,
    art_text_key: String,
    rmap_ubuf: wgpu::Buffer,
    rmap_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    rmap_text_key: String,
    /// Band overview lane captions.
    ov_text_ubuf: wgpu::Buffer,
    /// Where the canvas was last presented in the window (x, y, w, h), and
    /// the overview strip's rect on the canvas, for mouse hit testing.
    viewport: [f32; 4],
    ov_rect: Option<[f32; 4]>,
    /// Metronome: drawn by the overview pipeline (mode 2) with its own data.
    metro_ubuf: wgpu::Buffer,
    /// Strobe: drawn by the overview pipeline (mode 3) with its own data.
    strobe_ubuf: wgpu::Buffer,
    strobe_sbuf: wgpu::Buffer,
    strobe_bg: wgpu::BindGroup,
    strobe_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    strobe_text_ubuf: wgpu::Buffer,
    strobe_text_key: String,
    metro_sbuf: wgpu::Buffer,
    metro_bg: wgpu::BindGroup,
    ov_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    ov_text_key: String,
    scope_text_ubuf: wgpu::Buffer,
    scope_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    scope_text_key: String,
    card_text: Option<(wgpu::Texture, wgpu::BindGroup)>,
    card_key: String,
    /// The card's scale (1 = its 4K design size), raised in small windows.
    card_scale: f32,
    window: Arc<Window>,
    /// Card image size and rule (x, y, width) in image px.
    card_geom: ([f32; 2], [f32; 3]),
    /// Help overlay bind group and image size, when shown.
    overlay: Option<(wgpu::BindGroup, u32, u32)>,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    beam_bg: wgpu::BindGroup,
    scope_beam_bg: wgpu::BindGroup,
    gonio_bg: wgpu::BindGroup,
    spec_bg: wgpu::BindGroup,
    wave_bg: wgpu::BindGroup,
    present_bg: wgpu::BindGroup,
    beam_layout: wgpu::PipelineLayout,
    empty_layout: wgpu::PipelineLayout,
    gonio_layout: wgpu::PipelineLayout,
    spec_layout: wgpu::PipelineLayout,
    wave_layout: wgpu::PipelineLayout,
    present_layout: wgpu::PipelineLayout,
    overlay_layout: wgpu::PipelineLayout,
    pipes: Pipelines,
    shaders: Vec<Watched>, // beam, gonio, spectrum, present, wave, overlay, common, meters, spectrogram, overview
    frame_no: u32,
    /// Where the text layers outside their panels were last placed (strobe
    /// caption, scope readout, band captions), to clip their draws to.
    text_rects: TextRects,
    /// The scope's per-column bounds (see scope_bounds), kept for reuse.
    scope_bounds: Vec<[f32; 4]>,
}

#[derive(Default)]
struct TextRects {
    strobe: [f32; 4],
    scope: [f32; 4],
    lanes: [f32; 4],
}

/// Each draw on the canvas is a full-canvas triangle whose shader leaves
/// everything outside its rect alone; clipping it to that rect (a pixel
/// over, for rounding) spares the GPU the rest of the canvas and changes
/// nothing on it.
fn clip(rp: &mut wgpu::RenderPass<'static>, r: [f32; 4], canvas: (u32, u32)) {
    let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
    let x0 = (r[0].floor() - 1.0).clamp(0.0, cw);
    let y0 = (r[1].floor() - 1.0).clamp(0.0, ch);
    let x1 = ((r[0] + r[2]).ceil() + 1.0).clamp(x0, cw);
    let y1 = ((r[1] + r[3]).ceil() + 1.0).clamp(y0, ch);
    rp.set_scissor_rect(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
}

/// The most canvas columns the scope keeps bounds for (see scope_bounds);
/// a wider scope draws without them.
const SCOPE_BOUND_COLS: usize = 8192;

/// For each canvas column of the scope (`cols` of them, `dx` px between
/// points), the range of each lane's trace (x) and envelope (y..z) over
/// every point wave.wgsl's segment loop could visit from a pixel in that
/// column, with `reach` its loop's reach in segments: (trace low, trace
/// high, envelope low, envelope high), lane after lane. A pixel farther
/// than a line from all of it can't be touched by any of those segments (a
/// segment never strays outside its ends' range), so the shader skips the
/// loop there. Windows are a point wider each side than the loop needs.
fn scope_bounds(pts: &[[f32; 4]], lanes: usize, dx: f32, reach: usize, cols: usize, out: &mut Vec<[f32; 4]>) {
    let n = pts.len() / lanes;
    out.clear();
    if n == 0 {
        return;
    }
    // A column's points: from the loop's first for its left edge to its
    // last for its right, all within a fixed-width window.
    let w = (1.0 / dx).ceil() as usize + 2 * reach + 4;
    // Van Herk / Gil-Werman: the window's extremes from running ones,
    // forward and back, within blocks of its width.
    let mut fwd = vec![[0.0f32; 4]; n];
    let mut back = vec![[0.0f32; 4]; n];
    let merge = |a: [f32; 4], b: [f32; 4]| [a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])];
    let at = |i: usize, lane: usize| {
        let v = pts[i * lanes + lane];
        [v[0], v[0], v[1].min(v[2]), v[1].max(v[2])]
    };
    for lane in 0..lanes {
        for i in 0..n {
            fwd[i] = if i % w == 0 { at(i, lane) } else { merge(fwd[i - 1], at(i, lane)) };
        }
        for i in (0..n).rev() {
            back[i] = if i + 1 == n || (i + 1) % w == 0 { at(i, lane) } else { merge(back[i + 1], at(i, lane)) };
        }
        for c in 0..cols {
            let lo = ((c as f32 / dx).floor() as i64 - reach as i64 - 1).clamp(0, n as i64 - 1) as usize;
            let hi = (lo + w - 1).min(n - 1);
            // (Within one block, back[lo] runs to the block's end: wider
            // than the window, which only makes the bound looser.)
            out.push(merge(back[lo], fwd[hi]));
        }
    }
}

/// The smallest rect holding both.
fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, x1 - x0, y1 - y0]
}

/// Index of shaders/common.wgsl, and the shaders it is prepended to.
const COMMON: usize = 6;
const PANELS: [usize; 10] = [1, 2, 4, 7, 8, 9, 10, 11, 12, 13];

fn shader_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("shaders")
}

impl Renderer {
    pub fn new(window: Arc<Window>, canvas_size: (u32, u32)) -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or("no suitable GPU adapter")?;
        let info = adapter.get_info();
        eprintln!("gpu: {} ({:?})", info.name, info.backend);
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("dirge"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| e.to_string())?;
        device.on_uncaptured_error(Box::new(|e| eprintln!("gpu error: {e}")));

        // Prefer a non-sRGB surface so the present shader can encode and then
        // dither in display space (smooth glow gradients, no banding).
        let caps = surface.get_capabilities(&adapter);
        let base = caps.formats[0];
        let linear = base.remove_srgb_suffix();
        let (format, manual_srgb) = if caps.formats.contains(&linear) {
            (linear, true)
        } else {
            (base, false)
        };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let tex_as = |label, w, h, format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let tex = |label, w, h| tex_as(label, w, h, HDR);
        let canvas_view = tex("canvas", canvas_size.0, canvas_size.1);
        let smooth_view = tex_as("smooth mask", canvas_size.0, canvas_size.1, SMOOTH_MASK);
        let gonio_view = tex("gonio", GONIO_SIZE, GONIO_SIZE);
        // Waveform phosphor accumulates in canvas pixels.
        let scope_view = tex("scope", canvas_size.0, canvas_size.1);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let buf = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uni = wgpu::BufferUsages::UNIFORM;
        let instance_buf = buf(
            "segments",
            (MAX_SEGMENTS * std::mem::size_of::<Segment>()) as u64,
            wgpu::BufferUsages::VERTEX,
        );
        let scope_instance_buf = buf(
            "scope segments",
            (MAX_WAVE_LANES * WAVE_MAX_POINTS * std::mem::size_of::<Segment>()) as u64,
            wgpu::BufferUsages::VERTEX,
        );
        let beam_ubuf = buf("beam u", 16, uni);
        let scope_beam_ubuf = buf("scope beam u", 16, uni);
        let gonio_ubuf = buf("gonio u", 80, uni);
        let spec_ubuf = buf("spec u", 48, uni);
        let spec_sbuf = buf("spec data", (SPEC_COLS * 8) as u64, wgpu::BufferUsages::STORAGE);
        let wave_ubuf = buf("wave u", 64, uni);
        let wave_sbuf =
            buf("wave data", ((WAVE_MAX_POINTS + SCOPE_BOUND_COLS) * MAX_WAVE_LANES * 16) as u64, wgpu::BufferUsages::STORAGE);
        let present_ubuf = buf("present u", 80, uni);
        let overlay_ubuf = buf("overlay u", 32, uni);
        let theme_ubuf = buf("theme u", 224, uni);
        let meter_ubuf = buf("meter u", 160, uni);
        let sg_ubuf = buf("spectrogram u", 80, uni);
        // (64 bytes: rect, p, q, r; the metronome shares the shader.)
        let ov_ubuf = buf("overview u", 176, uni);
        // (48 bytes: rect, rule, tape; only the card sets the last two.)
        let card_ubuf = buf("card u", 48, uni);
        let rmap_ubuf = buf("return map labels u", 48, uni);
        let ov_text_ubuf = buf("band lane labels u", 48, uni);
        let scope_text_ubuf = buf("scope readout u", 48, uni);
        // (The metronome and strobe share the overview's shader, and so the
        // size of its uniforms.)
        let metro_ubuf = buf("metronome u", 176, uni);
        let strobe_ubuf = buf("strobe u", 176, uni);
        let strobe_sbuf = buf("strobe data", (STROBE_FLASHES * 16) as u64, wgpu::BufferUsages::STORAGE);
        let strobe_text_ubuf = buf("strobe label u", 48, uni);
        let metro_sbuf = buf("metronome data", (64 * 16) as u64, wgpu::BufferUsages::STORAGE);
        let bars_ubuf = buf("bars u", 64, uni);
        let bars_sbuf = buf("bars data", 64 * 16, wgpu::BufferUsages::STORAGE);
        let hist_ubuf = buf("hist u", 64, uni);
        let art_ubuf = buf("art u", 80, uni);
        let art_text_ubuf = buf("art caption u", 48, uni);
        let hist_sbuf = buf("hist data", (crate::hist::ROWS * 8) as u64, wgpu::BufferUsages::STORAGE);
        // The columns, then the lamp test's two worm slots (overview.wgsl).
        let ov_sbuf = buf("overview data", ((WORM_AT + 2 * WORM_SLOT) * 16) as u64, wgpu::BufferUsages::STORAGE);
        // Spectrogram ring: x = frequency row, y = time column; (dB, pan).
        let sg_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("spectrogram"),
            size: wgpu::Extent3d {
                width: crate::spectrogram::ROWS as u32,
                height: crate::spectrogram::COLS as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let sg_view = sg_tex.create_view(&Default::default());

        use wgpu::ShaderStages as S;
        let uniform_entry = |binding, vis| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: vis,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: S::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let samp_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: S::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bgl = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
        };
        let beam_bgl = bgl("beam", &[uniform_entry(0, S::VERTEX_FRAGMENT)]);
        let tex_bgl = bgl("textured", &[uniform_entry(0, S::FRAGMENT), tex_entry(1), samp_entry(2)]);
        let storage_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: S::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let spec_bgl = bgl("spectrum", &[uniform_entry(0, S::FRAGMENT), storage_entry(1)]);
        let wave_bgl = bgl("wave", &[uniform_entry(0, S::FRAGMENT), storage_entry(1), tex_entry(2)]);
        let theme_bgl = bgl("theme", &[uniform_entry(0, S::FRAGMENT)]);
        let label_bgl = bgl("labels", &[tex_entry(0)]);
        let sg_bgl = bgl(
            "spectrogram",
            &[
                uniform_entry(0, S::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: S::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        );

        let bg = |layout: &wgpu::BindGroupLayout, entries: &[wgpu::BindGroupEntry]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries })
        };
        fn e_buf(binding: u32, b: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource: b.as_entire_binding() }
        }
        fn e_tex(binding: u32, v: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) }
        }
        let e_samp = |binding| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::Sampler(&sampler) };
        let beam_bg = bg(&beam_bgl, &[e_buf(0, &beam_ubuf)]);
        let scope_beam_bg = bg(&beam_bgl, &[e_buf(0, &scope_beam_ubuf)]);
        let gonio_bg = bg(&tex_bgl, &[e_buf(0, &gonio_ubuf), e_tex(1, &gonio_view), e_samp(2)]);
        let spec_bg = bg(&spec_bgl, &[e_buf(0, &spec_ubuf), e_buf(1, &spec_sbuf)]);
        let wave_bg = bg(&wave_bgl, &[e_buf(0, &wave_ubuf), e_buf(1, &wave_sbuf), e_tex(2, &scope_view)]);
        let theme_bg = bg(&theme_bgl, &[e_buf(0, &theme_ubuf)]);
        let sg_bg = bg(&sg_bgl, &[e_buf(0, &sg_ubuf), e_tex(1, &sg_view)]);
        let ov_bg = bg(&spec_bgl, &[e_buf(0, &ov_ubuf), e_buf(1, &ov_sbuf)]);
        let metro_bg = bg(&spec_bgl, &[e_buf(0, &metro_ubuf), e_buf(1, &metro_sbuf)]);
        let strobe_bg = bg(&spec_bgl, &[e_buf(0, &strobe_ubuf), e_buf(1, &strobe_sbuf)]);
        let bars_bg = bg(&spec_bgl, &[e_buf(0, &bars_ubuf), e_buf(1, &bars_sbuf)]);
        let hist_bg = bg(&spec_bgl, &[e_buf(0, &hist_ubuf), e_buf(1, &hist_sbuf)]);
        let present_bgl = bgl("present", &[uniform_entry(0, S::FRAGMENT), tex_entry(1), samp_entry(2), tex_entry(3)]);
        let present_bg =
            bg(&present_bgl, &[e_buf(0, &present_ubuf), e_tex(1, &canvas_view), e_samp(2), e_tex(3, &smooth_view)]);

        let pl = |layouts: &[&wgpu::BindGroupLayout]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: layouts,
                push_constant_ranges: &[],
            })
        };
        let beam_layout = pl(&[&beam_bgl]);
        let empty_layout = pl(&[]);
        let gonio_layout = pl(&[&tex_bgl, &theme_bgl]);
        let spec_layout = pl(&[&spec_bgl, &theme_bgl, &label_bgl]);
        let wave_layout = pl(&[&wave_bgl, &theme_bgl]);
        let sg_layout = pl(&[&sg_bgl, &theme_bgl, &label_bgl]);
        let ov_layout = pl(&[&spec_bgl, &theme_bgl]);
        // Every canvas pipeline gets its own layout object, even where the
        // layouts are identical: wgpu keeps a pipeline's expected uniform
        // sizes across pipelines that share a layout object, and the panels'
        // uniforms differ in size.
        let bars_layout = pl(&[&spec_bgl, &theme_bgl, &label_bgl]);
        let hist_layout = pl(&[&spec_bgl, &theme_bgl, &label_bgl]);
        let art_bgl = bgl("art", &[uniform_entry(0, S::FRAGMENT), tex_entry(1), samp_entry(2), tex_entry(3)]);
        let art_layout = pl(&[&art_bgl, &theme_bgl]);
        let blank_view = {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("blank"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                t.as_image_copy(),
                &[0u8; 4],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            t.create_view(&Default::default())
        };
        let meters_layout = pl(&[&tex_bgl, &theme_bgl]);
        let card_layout = pl(&[&tex_bgl, &theme_bgl]);
        let present_layout = pl(&[&present_bgl]);
        let overlay_layout = pl(&[&tex_bgl]);

        let shaders = SHADERS
            .iter()
            .map(|&(n, builtin)| Watched { path: shader_dir().join(format!("{n}.wgsl")), builtin, mtime: None, loaded: false })
            .collect();

        let mut r = Self {
            gpu: info,
            timing: FrameTiming::default(),
            surface,
            device,
            queue,
            config,
            manual_srgb,
            canvas_size,
            canvas_view,
            smooth_view,
            gonio_view,
            scope_view,
            instance_buf,
            scope_instance_buf,
            scope_segments: Vec::with_capacity(MAX_WAVE_LANES * WAVE_MAX_POINTS),
            beam_ubuf,
            scope_beam_ubuf,
            gonio_ubuf,
            spec_ubuf,
            spec_sbuf,
            wave_ubuf,
            wave_sbuf,
            present_ubuf,
            overlay_ubuf,
            theme_ubuf,
            theme_bg,
            meter_ubuf,
            sg_ubuf,
            sg_tex,
            sg_bg,
            sg_layout,
            bars_layout,
            hist_layout,
            meters_layout,
            card_layout,
            sg_blank: Vec::new(),
            label_bgl,
            ov_ubuf,
            ov_sbuf,
            worm_slots: [None; 2],
            ov_bg,
            ov_layout,
            labels: None,
            labels_key: String::new(),
            meter_text: None,
            meter_text_key: String::new(),
            card_ubuf,
            bars_ubuf,
            bars_sbuf,
            bars_bg,
            hist_ubuf,
            hist_sbuf,
            hist_bg,
            hist_labels: None,
            hist_labels_key: String::new(),
            art_layout,
            art_ubuf,
            art_bgl,
            art_cur: None,
            art_ghost: None,
            art_bg: None,
            blank_view,
            art_key: (0, 0, 0),
            art_shown_at: Instant::now(),
            art_seen_at: Instant::now(),
            ghost_at: Instant::now(),
            ghost_l0: 0.0,
            art_text: None,
            art_text_ubuf,
            art_text_key: String::new(),
            rmap_ubuf,
            rmap_text: None,
            rmap_text_key: String::new(),
            ov_text_ubuf,
            viewport: [0.0; 4],
            ov_rect: None,
            metro_ubuf,
            strobe_ubuf,
            strobe_sbuf,
            strobe_bg,
            strobe_text: None,
            strobe_text_ubuf,
            strobe_text_key: String::new(),
            metro_sbuf,
            metro_bg,
            ov_text: None,
            ov_text_key: String::new(),
            scope_text_ubuf,
            scope_text: None,
            scope_text_key: String::new(),
            card_text: None,
            card_key: String::new(),
            card_scale: 1.0,
            window: window.clone(),
            card_geom: ([0.0; 2], [0.0; 3]),
            overlay: None,
            tex_bgl,
            sampler,
            beam_bg,
            scope_beam_bg,
            gonio_bg,
            spec_bg,
            wave_bg,
            present_bg,
            beam_layout,
            empty_layout,
            gonio_layout,
            spec_layout,
            wave_layout,
            present_layout,
            overlay_layout,
            pipes: Pipelines::default(),
            shaders,
            frame_no: 0,
            text_rects: TextRects::default(),
            scope_bounds: Vec::new(),
        };
        r.check_reload();
        Ok(r)
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Rebuild any pipeline whose shader file changed on disk. A shader with an
    /// error is reported and the previous working version is kept.
    pub fn check_reload(&mut self) {
        for i in 0..self.shaders.len() {
            let m = std::fs::metadata(&self.shaders[i].path).and_then(|m| m.modified()).ok();
            let first = !self.shaders[i].loaded;
            if first || (m.is_some() && m != self.shaders[i].mtime) {
                self.shaders[i].loaded = true;
                self.shaders[i].mtime = m;
                if i == COMMON {
                    // Shared material code: rebuild every panel that includes it.
                    if !first {
                        let ok = PANELS.iter().all(|&j| self.build(j));
                        if ok {
                            eprintln!("reloaded {} (all panels)", self.shaders[i].path.display());
                        }
                    }
                } else if self.build(i) && !first {
                    eprintln!("reloaded {}", self.shaders[i].path.display());
                }
            }
        }
    }

    fn build(&mut self, which: usize) -> bool {
        let path = &self.shaders[which].path;
        let mut src = match self.shaders[which].source() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{e}");
                return false;
            }
        };
        if PANELS.contains(&which) {
            match self.shaders[COMMON].source() {
                Ok(common) => src = common + &src,
                Err(e) => {
                    eprintln!("{e}");
                    return false;
                }
            }
        }
        let d = &self.device;
        d.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = d.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: path.file_name().and_then(|n| n.to_str()),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        });
        let additive = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        };
        let scale = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::Constant,
            operation: wgpu::BlendOperation::Add,
        };
        let decay = wgpu::BlendState { color: scale, alpha: scale };
        let over = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
        let seg_attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Float32];
        let seg_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Segment>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &seg_attrs,
        };

        let mk = |layout: &wgpu::PipelineLayout,
                  vs: &str,
                  fs: &str,
                  format: wgpu::TextureFormat,
                  blend: Option<wgpu::BlendState>,
                  buffers: &[wgpu::VertexBufferLayout],
                  mask: Mask| {
            // The most any layer marked the pixel.
            let most = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Max,
            };
            let targets = [
                Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL }),
                (mask != Mask::Off).then_some(wgpu::ColorTargetState {
                    format: SMOOTH_MASK,
                    blend: Some(wgpu::BlendState { color: most, alpha: most }),
                    write_mask: if mask == Mask::Smooth { wgpu::ColorWrites::RED } else { wgpu::ColorWrites::empty() },
                }),
            ];
            let targets = if mask == Mask::Off { &targets[..1] } else { &targets[..] };
            d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets,
                }),
                multiview: None,
                cache: None,
            })
        };

        let surface_fmt = self.config.format;
        if which == COMMON {
            pollster::block_on(d.pop_error_scope());
            return true;
        }
        let built: Vec<wgpu::RenderPipeline> = match which {
            0 => vec![
                mk(&self.beam_layout, "vs_beam", "fs_beam", HDR, Some(additive), &[seg_layout], Mask::Off),
                mk(&self.empty_layout, "vs_full", "fs_decay", HDR, Some(decay), &[], Mask::Off),
            ],
            // On the canvas: the card's text layers, the panels with axis
            // labels, and the dot displays mark the smooth mask; the rest
            // leave it alone.
            1 => vec![mk(&self.gonio_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Keep)],
            2 => vec![mk(&self.spec_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            3 => vec![mk(&self.present_layout, "vs_full", "fs", surface_fmt, None, &[], Mask::Off)],
            4 => vec![mk(&self.wave_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Keep)],
            7 => vec![mk(&self.meters_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            8 => vec![mk(&self.sg_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            9 => vec![mk(&self.ov_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            10 => vec![mk(&self.card_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            11 => vec![mk(&self.bars_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            12 => vec![mk(&self.hist_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Smooth)],
            13 => vec![mk(&self.art_layout, "vs_full", "fs", HDR, Some(over), &[], Mask::Keep)],
            _ => vec![mk(
                &self.overlay_layout,
                "vs_full",
                "fs",
                surface_fmt,
                Some(wgpu::BlendState::ALPHA_BLENDING),
                &[],
                Mask::Off,
            )],
        };
        if let Some(err) = pollster::block_on(d.pop_error_scope()) {
            eprintln!("shader error in {}:\n{err}", path.display());
            return false;
        }
        let mut it = built.into_iter();
        match which {
            0 => {
                self.pipes.beam = it.next();
                self.pipes.decay = it.next();
            }
            1 => self.pipes.gonio = it.next(),
            2 => self.pipes.spectrum = it.next(),
            3 => self.pipes.present = it.next(),
            4 => self.pipes.wave = it.next(),
            7 => self.pipes.meters = it.next(),
            8 => self.pipes.spectrogram = it.next(),
            9 => self.pipes.overview = it.next(),
            10 => self.pipes.card = it.next(),
            11 => self.pipes.bars = it.next(),
            12 => self.pipes.hist = it.next(),
            13 => self.pipes.art = it.next(),
            _ => self.pipes.overlay = it.next(),
        }
        true
    }

    /// Show (Some) or hide (None) the help overlay.
    /// A window position (physical px) on the canvas, if it's inside it.
    pub fn window_to_canvas(&self, x: f32, y: f32) -> Option<[f32; 2]> {
        let [vx, vy, vw, vh] = self.viewport;
        if vw <= 0.0 || x < vx || y < vy || x >= vx + vw || y >= vy + vh {
            return None;
        }
        let k = self.canvas_size.0 as f32 / vw;
        Some([(x - vx) * k, (y - vy) * k])
    }

    /// Logical screen px per canvas px.
    fn shown(&self) -> f32 {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        (self.config.width as f32 / cw).min(self.config.height as f32 / ch) / self.window.scale_factor() as f32
    }

    /// Visible overview columns at the current window size: the design count
    /// (OVERVIEW_COLS / BAND_COLS), or fewer when the window is too small to
    /// show them at their minimum pitch.
    pub fn overview_cols(&self, bands: bool) -> usize {
        let ch = self.canvas_size.1 as f32;
        let w = self.canvas_size.0 as f32 - 0.12 * ch;
        let (most, min) = if bands { (BAND_COLS, BAND_MIN_PITCH) } else { (OVERVIEW_COLS, OVERVIEW_MIN_PITCH) };
        let fit = (w * self.shown() / min).floor() as usize;
        fit.clamp(16, most)
    }

    /// The waveform overview's columns: one a pixel on the screen across the
    /// strip (as the render below has it: the canvas less its side margins,
    /// as shown in the window), so each holds the peak and RMS of just the
    /// tape under a pixel you see. (Finer columns, a canvas pixel each,
    /// were filtered down to the window: in a small one, seven or so to a
    /// pixel, averaged and only partly caught, they shimmered as they
    /// scrolled, and a pixel showed less than its peak.)
    pub fn wave_cols(&self) -> usize {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        let shown = (self.config.width as f32 / cw).min(self.config.height as f32 / ch).min(1.0);
        (((cw - 0.12 * ch) * shown).floor() as usize).min(WAVE_COLS)
    }

    /// The overview strip on the canvas (x, y, w, h), when it was drawn last frame.
    pub fn overview_rect(&self) -> Option<[f32; 4]> {
        self.ov_rect
    }

    pub fn set_overlay(&mut self, img: Option<&crate::text::TextImage>) {
        self.overlay = img.map(|img| {
            let size = wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 };
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("overlay"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                tex.as_image_copy(),
                &img.pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(img.width * 2),
                    rows_per_image: None,
                },
                size,
            );
            let view = tex.create_view(&Default::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overlay"),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.overlay_ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            (bg, img.width, img.height)
        });
    }

    /// Panel rectangles in canvas pixels: (left square, correlation bar,
    /// right panel, meter strip).
    #[allow(clippy::type_complexity)]
    fn layout(
        &self,
        mode: LayoutMode,
        meters: bool,
        overview: bool,
    ) -> (Option<[f32; 4]>, [f32; 4], Option<[f32; 4]>, Option<[f32; 4]>) {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        let m = 0.06 * ch;
        let gap = 0.02 * ch;
        let bar_h = 0.025 * ch;
        let strip_w = 0.17 * ch;
        // Right edge of the panel area: the strip (and a gap) take the rest.
        let right_edge = if meters { cw - m - strip_w - 0.6 * m } else { cw - m };
        let strip = |y: f32, h: f32| meters.then_some([cw - m - strip_w, y, strip_w, h]);
        // With the overview on, the panels sit in a band from OVERVIEW_BAND
        // down to BOTTOM_BAND above the bottom (room for the card and the
        // metronome), and the overview fills the top; without it, they're
        // centered.
        let (band_top, band_h) = if overview { (OVERVIEW_BAND * ch, (1.0 - OVERVIEW_BAND - BOTTOM_BAND) * ch) } else { (0.0, ch) };
        let fit = |s: f32| s.min(band_h - gap - bar_h);
        match mode {
            LayoutMode::Both => {
                let s = fit(if meters { 0.62 } else { 0.66 } * ch);
                let total = s + gap + bar_h;
                let y = band_top + (band_h - total) / 2.0;
                let sx = m + s + m;
                (
                    Some([m, y, s, s]),
                    [m, y + s + gap, s, bar_h],
                    Some([sx, y, right_edge - sx, total]),
                    strip(y, total),
                )
            }
            LayoutMode::Gonio => {
                let s = fit(0.78 * ch);
                let total = s + gap + bar_h;
                let (x, y) = ((m + right_edge) / 2.0 - s / 2.0, band_top + (band_h - total) / 2.0);
                (Some([x, y, s, s]), [x, y + s + gap, s, bar_h], None, strip(y, total))
            }
            LayoutMode::Right => {
                let (y, h) = if overview { (band_top, band_h) } else { (0.15 * ch, 0.7 * ch) };
                (None, [0.0; 4], Some([m, y, right_edge - m, h]), strip(y, h))
            }
        }
    }

    /// Compact mode's layout (see Compact), drawing the folded card at its
    /// size on the way: values at least COMPACT_CARD_PX on screen, as far as
    /// COMPACT_CARD of the height and the width allow.
    fn compact_layout(&mut self, p: &FrameParams, shown: f32) -> Compact {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        let unit = ch / 2160.0;
        let m = 0.05 * ch;
        let gap = 0.035 * ch;
        let card = p.card.as_ref().map(|c| {
            let step = |s: f32| ((s * 20.0).floor() / 20.0).max(1.0);
            let want = COMPACT_CARD_PX / (crate::card::VALUE_PX * unit * shown);
            let room = COMPACT_CARD * ch / ((crate::card::HEIGHT + crate::card::ROW_HEIGHT) * unit);
            let mut scale = step(want.min(room));
            self.update_card(c, scale);
            let max_w = cw - 2.0 * m;
            if self.card_geom.0[0] > max_w && scale > 1.0 {
                scale = step(scale * max_w / self.card_geom.0[0]);
                self.update_card(c, scale);
            }
            let [w, h] = self.card_geom.0;
            [(cw - m - w).round(), (ch - m - h).round(), w, h]
        });
        let card_top = card.map_or(ch - m, |r| r[1]);
        let overview = [m, m, cw - 2.0 * m, (COMPACT_OVERVIEW * ch).round()];
        let y = overview[1] + overview[3] + gap;
        let instrument = [m, y, cw - 2.0 * m, (card_top - gap - y).max(0.08 * ch)];
        // Labels at least COMPACT_LABEL_PX on screen, but the bars keep at
        // least half their panel (their label margins are 120 units tall).
        let text = (COMPACT_LABEL_PX / (22.0 * unit * shown)).min(0.5 * instrument[3] / (120.0 * unit)).max(1.0);
        Compact { overview, instrument, card, text }
    }

    /// Re-rasterize the right panel's axis labels when the panel or its mode changes.
    fn update_labels(&mut self, axis: crate::labels::Axis, rect: [f32; 4], unit: f32, p: &FrameParams) {
        let key = format!("{axis:?}{rect:?}{unit}{:?}{:?}", p.f_range, p.db_range);
        if key == self.labels_key && self.labels.is_some() {
            return;
        }
        self.labels_key = key;
        let img = crate::labels::build(axis, rect, unit, p.f_range, p.db_range);
        let old = self.labels.take();
        self.labels = Some(self.label_texture(old, &img));
    }

    /// The album art pane in `rect`: the picture fitted to the pane (see
    /// art::fit) in screen pixels, drawn into a texture at exactly its size
    /// on the canvas, centered above a caption saying what it is. Redrawn
    /// only when the art, its size or the pane changes.
    fn update_art(&mut self, a: &ArtView, rect: [f32; 4]) {
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        let unit = ch / 2160.0;
        // Screen (physical) px per canvas px.
        let phys = (self.config.width as f32 / cw).min(self.config.height as f32 / ch);
        let pad = 36.0 * unit;
        // The caption at least COMPACT_LABEL_PX on screen.
        let cap_px = (22.0 * unit).max(COMPACT_LABEL_PX / self.shown());
        // (Two lines with an album: its title over the picture's facts.)
        let album = a.album.filter(|_| !a.pending);
        let cap_h = if album.is_some() { 4.0 * cap_px } else { 2.4 * cap_px };
        let area = [rect[0] + pad, rect[1] + pad, rect[2] - 2.0 * pad, rect[3] - 2.0 * pad - cap_h];
        let (img, tex_size, enlarge) = match a.art {
            Some(art) => {
                let ((sw, sh), enlarge) = crate::art::fit(art.width, art.height, area[2] * phys, area[3] * phys);
                let (tw, th) = (((sw as f32 / phys).round() as u32).max(1), ((sh as f32 / phys).round() as u32).max(1));
                let x = (area[0] + (area[2] - tw as f32) / 2.0).round();
                let y = (area[1] + (area[3] - th as f32) / 2.0).round();
                ([x, y, tw as f32, th as f32], (tw, th), enlarge)
            }
            None => ([0.0; 4], (1, 1), false),
        };
        let key = (a.art.map_or(0, |r| r as *const _ as usize), tex_size.0, tex_size.1);
        let now = Instant::now();
        // Away (the pane hidden) for a moment: the tube wasn't drawing it,
        // so whatever shows now starts fresh, with no ghost.
        let fresh = now.duration_since(self.art_seen_at).as_secs_f32() > 0.25;
        self.art_seen_at = now;
        if fresh {
            self.art_shown_at = now;
            self.art_ghost = None;
        }
        if key != self.art_key || self.art_cur.is_none() {
            let resized = key.0 == self.art_key.0;
            let prev = self.art_cur.take();
            if resized {
                // The same picture at a new size: no change on the tube.
                self.art_ghost = None;
            } else {
                // A picture replaced (not the blank while the next one
                // loads): it glows on, from the level its afterglow had
                // built up to.
                if let (Some(prev), false, true) = (prev, fresh, self.art_key.0 != 0) {
                    self.ghost_l0 = afterglow_charge(now.duration_since(self.art_shown_at).as_secs_f32());
                    self.ghost_at = now;
                    self.art_ghost = Some(prev);
                }
                self.art_shown_at = now;
            }
            self.art_key = key;
            let pixels = a.art.map_or_else(|| vec![0u8; 4], |art| art.render(tex_size.0, tex_size.1, enlarge));
            let size = wgpu::Extent3d { width: tex_size.0, height: tex_size.1, depth_or_array_layers: 1 };
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("art"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // sRGB: sampled as linear light, as the canvas works in.
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                tex.as_image_copy(),
                &pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(tex_size.0 * 4), rows_per_image: None },
                size,
            );
            let view = tex.create_view(&Default::default());
            self.art_cur = Some((tex, view, img));
            self.art_bg = None;
        }
        // The afterglow: building under the picture shown, dying on the one
        // it replaced (gone once too faint to see).
        let charge = afterglow_charge(now.duration_since(self.art_shown_at).as_secs_f32());
        let ghost = self.ghost_l0 * afterglow_left(now.duration_since(self.ghost_at).as_secs_f32());
        if self.art_ghost.is_some() && ghost < 0.002 {
            self.art_ghost = None;
            self.art_bg = None;
        }
        if self.art_bg.is_none() {
            let cur = self.art_cur.as_ref().map_or(&self.blank_view, |c| &c.1);
            let gv = self.art_ghost.as_ref().map_or(&self.blank_view, |g| &g.1);
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("art"),
                layout: &self.art_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.art_ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(cur) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(gv) },
                ],
            });
            self.art_bg = Some(bg);
        }
        let line_px = ch / 1080.0;
        let has = a.art.is_some() as u32 as f32;
        let gimg = self.art_ghost.as_ref().map_or([0.0; 4], |g| g.2);
        let gl = if self.art_ghost.is_some() { ghost } else { 0.0 };
        self.queue.write_buffer(
            &self.art_ubuf,
            0,
            bytes(&[rect, img, [has, line_px, 0.0, 0.0], gimg, [charge, gl, 0.0, 0.0]]),
        );
        // The caption: what the picture is, or that there's none.
        let text = match (a.art, a.pending) {
            (Some(art), _) => art.caption.clone(),
            (None, true) => String::new(),
            (None, false) => "no art".to_string(),
        };
        let crect = if a.art.is_some() { [rect[0], rect[1] + rect[3] - pad - cap_h, rect[2], cap_h] } else { rect };
        let year = a.year;
        let key = format!("{album:?}{year:?}{text}{crect:?}");
        if key != self.art_text_key || self.art_text.is_none() {
            self.art_text_key = key;
            let img = crate::labels::build_art_caption(album, year, &text, crect, cap_px);
            let old = self.art_text.take();
            self.art_text = Some(self.upload_text(old, &img, &self.art_text_ubuf));
        }
        self.queue.write_buffer(&self.art_text_ubuf, 0, bytes(&[crect, [0.0; 4], [0.0; 4]]));
    }

    /// Re-rasterize the histogram's labels when its scale, caption or panel changes.
    fn update_hist_labels(&mut self, h: &HistView, rect: [f32; 4]) {
        let key = format!("{:?}{}{rect:?}", h.scale, h.caption);
        if key == self.hist_labels_key && self.hist_labels.is_some() {
            return;
        }
        self.hist_labels_key = key;
        let unit = self.canvas_size.1 as f32 / 2160.0;
        let img = crate::labels::build_hist(h.scale, h.caption, rect, unit);
        let old = self.hist_labels.take();
        self.hist_labels = Some(self.label_texture(old, &img));
    }

    /// Upload a label image (label_bgl layout), reusing `slot` when the size matches.
    fn label_texture(
        &self,
        slot: Option<(wgpu::Texture, wgpu::BindGroup)>,
        img: &crate::text::TextImage,
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let size = wgpu::Extent3d { width: img.width.max(1), height: img.height.max(1), depth_or_array_layers: 1 };
        let slot = slot.filter(|(t, _)| t.size() == size).unwrap_or_else(|| {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("labels"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("labels"),
                layout: &self.label_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            (tex, bg)
        });
        if img.width > 0 && img.height > 0 {
            self.queue.write_texture(
                slot.0.as_image_copy(),
                &img.pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(img.width * 2), rows_per_image: None },
                size,
            );
        }
        slot
    }

    /// Re-rasterize the strip's text layer when its content or size changes.
    fn update_meter_text(&mut self, geom: &strip::Geom, readouts: &[(String, String)]) {
        let key = format!("{:?}{:?}", geom.rect, readouts);
        if key == self.meter_text_key && self.meter_text.is_some() {
            return;
        }
        self.meter_text_key = key;
        let img = strip::rasterize(geom, readouts);
        let old = self.meter_text.take();
        self.meter_text = Some(self.upload_text(old, &img, &self.meter_ubuf));
    }

    /// Upload an RG8 text image, reusing `slot`'s texture when the size
    /// matches. The bind group pairs it with `ubuf` (tex_bgl layout).
    fn upload_text(
        &self,
        slot: Option<(wgpu::Texture, wgpu::BindGroup)>,
        img: &crate::text::TextImage,
        ubuf: &wgpu::Buffer,
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let size = wgpu::Extent3d { width: img.width.max(1), height: img.height.max(1), depth_or_array_layers: 1 };
        let slot = slot.filter(|(t, _)| t.size() == size).unwrap_or_else(|| {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("text"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("text"),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            (tex, bg)
        });
        if img.width > 0 && img.height > 0 {
            self.queue.write_texture(
                slot.0.as_image_copy(),
                &img.pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(img.width * 2), rows_per_image: None },
                size,
            );
        }
        slot
    }

    /// Re-rasterize the file card when its content changes.
    fn update_card(&mut self, c: &CardView, scale: f32) {
        let key = format!("{}{}{:?}{:?}{scale}", c.title, c.more, c.fold, c.fields);
        if key == self.card_key && self.card_text.is_some() {
            return;
        }
        self.card_key = key;
        self.card_scale = scale;
        let unit = self.canvas_size.1 as f32 / 2160.0 * scale;
        let card = crate::card::build(c.title, c.more, c.fields, c.fold, unit);
        self.card_geom = ([card.image.width as f32, card.image.height as f32], card.rule);
        let old = self.card_text.take();
        self.card_text = Some(self.upload_text(old, &card.image, &self.card_ubuf));
    }

    /// The lamp test's worms (see lamp.rs): this round's and the next
    /// one's, each in its slot of the overview's data buffer (made in a
    /// tenth of a millisecond, when its round, the seed or the matrix
    /// changes).
    fn feed_worms(&mut self, w: usize, h: usize, clock: f32, seed: u32) {
        if w * h > WORM_MAX || w == 0 {
            return;
        }
        // The round playing, as the shader counts them.
        let cycle = 2.0 * LAMP_ROW_S * h as f32 + LAMP_REST_S;
        let round = ((clock.max(0.0) / cycle).floor() as i64 / LAMP_PATHS) as i32;
        for r in [round, round + 1] {
            let key = (w, h, r, seed);
            let slot = (r % 2) as usize;
            if self.worm_slots[slot] == Some(key) {
                continue;
            }
            // Each round's worm from the test's seed and the round.
            let steps = crate::lamp::worm(w, h, (seed as u64) << 32 | r as u32 as u64);
            let mut data: Vec<f32> = vec![w as f32, h as f32, r as f32, 0.0];
            data.extend(steps.iter().map(|&s| s as f32));
            self.queue.write_buffer(&self.ov_sbuf, ((WORM_AT + slot * WORM_SLOT) * 16) as u64, bytes(&data));
            self.worm_slots[slot] = Some(key);
        }
    }

    /// The window's surface: its pixel format, size and how frames are
    /// paced ("FIFO": each waits for the display's refresh, vsync), and
    /// the canvas the panels draw into (size, format).
    pub fn surface_info(&self) -> (wgpu::TextureFormat, (u32, u32), wgpu::PresentMode, (u32, u32), wgpu::TextureFormat) {
        (self.config.format, (self.config.width, self.config.height), self.config.present_mode, self.canvas_size, HDR)
    }

    pub fn render(&mut self, p: &FrameParams) {
        let t0 = std::time::Instant::now();
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        let t1 = std::time::Instant::now();
        let target = frame.texture.create_view(&Default::default());
        let shown = self.shown();
        let compact = p.compact.then(|| self.compact_layout(p, shown));
        let (gonio_rect, bar_rect, spec_rect, strip_rect) = match &compact {
            Some(c) => (None, [0.0; 4], Some(c.instrument), None),
            None => self.layout(p.layout, p.meters.is_some(), p.overview.is_some()),
        };
        let line_px = self.canvas_size.1 as f32 / 1080.0;
        if let (Some(mv), Some(rect)) = (&p.meters, strip_rect) {
            let geom = strip::geometry(rect, self.canvas_size.1 as f32);
            self.update_meter_text(&geom, mv.readouts);
            let b = &geom.bars;
            self.queue.write_buffer(
                &self.meter_ubuf,
                0,
                bytes(&[
                    rect,
                    b[0],
                    b[1],
                    b[2],
                    b[3],
                    [mv.peak[0], mv.peak[1], mv.rms[0], mv.rms[1]],
                    [mv.hold[0], mv.hold[1], mv.momentary, mv.short_term],
                    [mv.momentary_max, mv.over[0], mv.over[1], line_px],
                    [geom.y_top, geom.y_bot, strip::KNEE_DB, strip::KNEE_FRAC],
                    [strip::BOTTOM_DB, geom.lamp_h, geom.lamp_gap, p.grid as u32 as f32],
                ]),
            );
        }
        // Overview: centered in the top margin, across the full panel width.
        // In a small window the dots keep their on-screen size (fewer
        // columns, see overview_cols) and the strip grows within the margin
        // to keep a few rows. In compact mode it has the top of the canvas.
        let ov_line = line_px.max(OVERVIEW_MIN_LINE / shown);
        // The lamp test's matrix (columns, rows), for the worm.
        let mut lamp_grid = None;
        let ov_rect = p.overview.as_ref().and_then(|ov| {
            let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
            let unit = ch / 2160.0;
            let top = [gonio_rect, spec_rect, strip_rect].iter().flatten().map(|r| r[1]).fold(ch, f32::min);
            let m = 0.06 * ch;
            let w = cw - 2.0 * m;
            let cols = ov.n.min(if ov.wave { WAVE_COLS } else if ov.bands { BAND_COLS } else { OVERVIEW_COLS });
            let pitch = w / cols as f32;
            // Band lanes get more height than the dot matrix.
            let rect = if let Some(c) = &compact {
                c.overview
            } else {
                // The space above the panels, as a tall field of dots (or
                // tall band lanes), like compact mode's.
                let y = (OVERVIEW_TOP * ch).round();
                let h = (top - OVERVIEW_GAP * ch - y).round();
                if h < 5.0 * pitch.max(4.0 * unit) {
                    return None;
                }
                [m, y, w, h]
            };
            let h = rect[3];
            let mut rows = (h / pitch).floor() as i32;
            if rows % 2 == 0 {
                rows -= 1;
            }
            let n = ov.cols.len().min(if ov.wave { 2 * (cols + 3 + 2 * WAVE_MARGIN) } else { cols + 3 + if ov.bands { 0 } else { 2 * OV_MARGIN } });
            self.queue.write_buffer(&self.ov_sbuf, 0, bytes(&ov.cols[..n]));
            // (Worms only for the worm, held: it's out of the shuffle.)
            if let (Some((clock, _)), false, Some(WORM_PATH)) = (ov.lamp_test, ov.bands, ov.lamp_path) {
                // (As the shader counts them: the whole columns that fit.)
                let m = (rect[2] * 0.5 / pitch).floor() as usize;
                lamp_grid = Some((2 * m, rows.max(1) as usize, clock, ov.lamp_seed));
            }
            let splice_at = |j: usize| -> [f32; 4] { std::array::from_fn(|i| ov.splices.get(j + i).copied().unwrap_or(0.0)) };
            // Bands: p.w is the gap between lanes instead of the dot rows.
            let gap = 10.0 * unit;
            self.queue.write_buffer(
                &self.ov_ubuf,
                0,
                bytes(&[
                    rect,
                    [cols as f32, ov.frac, pitch, if ov.bands { gap } else { rows.max(1) as f32 }],
                    [ov_line, p.grid as u32 as f32, 0.35, if ov.wave { 4.0 } else { ov.bands as u32 as f32 }],
                    [ov.warm, ov.splices.len().min(OV_SPLICES) as f32, ov.mark.unwrap_or(0.0), ov.mark.is_some() as u32 as f32],
                    splice_at(0),
                    splice_at(4),
                    [ov.head.unwrap_or(0.0), ov.head.is_some() as u32 as f32, ov.tail.unwrap_or(0.0), ov.tail.is_some() as u32 as f32],
                    [ov.lamp_test.map_or(0.0, |l| l.0), ov.lamp_test.map_or(0.0, |l| l.1), ov.hover, ov.latch],
                    [ov.lamp_seed as f32, ov.lamp_path.map_or(0.0, |k| k as f32 + 1.0), if ov.wave {
                        ov.travel.clamp(-2.0 * WAVE_MARGIN as f32, 2.0 * WAVE_MARGIN as f32)
                    } else if ov.bands {
                        0.0
                    } else {
                        ov.travel.clamp(-(OV_MARGIN as f32), OV_MARGIN as f32)
                    }, p.unlit],
                    ov.ruler,
                    [ov.band_weights[0], ov.band_weights[1], ov.band_weights[2], 0.0],
                ]),
            );
            if ov.bands && !ov.wave {
                // Lane captions in the left margin (card shader text layer).
                let lrect = [0.0, rect[1], rect[0], rect[3]];
                // Compact: H / M / L, at least COMPACT_LABEL_PX on screen
                // (within a lane's height).
                let lane = (rect[3] - 2.0 * gap) / 3.0;
                let short = compact.as_ref().map(|_| (COMPACT_LABEL_PX / shown).max(17.0 * unit).min(0.8 * lane));
                let key = format!("{lrect:?}{short:?}");
                if key != self.ov_text_key || self.ov_text.is_none() {
                    self.ov_text_key = key;
                    let img = crate::labels::build_band_lanes(lrect, gap, unit, short);
                    let old = self.ov_text.take();
                    self.ov_text = Some(self.upload_text(old, &img, &self.ov_text_ubuf));
                }
                self.queue.write_buffer(&self.ov_text_ubuf, 0, bytes(&[lrect, [0.0; 4]]));
                self.text_rects.lanes = lrect;
            }
            Some(rect)
        });
        // Strobe: under the overview's left end, centered in the gap above
        // the panels (the lit arc of the platter's edge, by the lamp).
        // The power-on lamp test, for the metronome's and strobe's strips.
        if let Some((w, h, clock, seed)) = lamp_grid {
            self.feed_worms(w, h, clock, seed);
        }
        let lamp_w = [p.lamp_test.map_or(0.0, |l| l.0), p.lamp_test.map_or(0.0, |l| l.1), 0.0, 0.0];
        let strobe_rect = match (&p.strobe, ov_rect) {
            (Some(sv), Some(ov)) => {
                let ch = self.canvas_size.1 as f32;
                let unit = ch / 2160.0;
                let below = [gonio_rect, spec_rect, strip_rect].iter().flatten().map(|r| r[1]).fold(ch, f32::min);
                let gap = below - (ov[1] + ov[3]);
                let pitch = (STROBE_PITCH * unit).max(STROBE_MIN_PITCH / shown).min(0.8 * gap).round().max(1.0);
                let rect = [ov[0], (ov[1] + ov[3] + (gap - pitch) / 2.0).round(), STROBE_DOTS as f32 * pitch, pitch];
                let k = sv.phases.len().min(STROBE_FLASHES);
                let data: Vec<[f32; 4]> = (0..STROBE_FLASHES).map(|j| [sv.phases.get(j).copied().unwrap_or(0.0), 0.0, 0.0, 0.0]).collect();
                self.queue.write_buffer(&self.strobe_sbuf, 0, bytes(&data));
                self.queue.write_buffer(
                    &self.strobe_ubuf,
                    0,
                    bytes(&[
                        rect,
                        [STROBE_DOTS as f32, k.max(1) as f32, pitch, sv.lamp as u32 as f32],
                        [line_px, p.grid as u32 as f32, 0.0, 3.0],
                        [1.0, 0.0, 0.0, 0.0],
                        [0.0; 4],
                        [0.0; 4],
                        [0.0; 4],
                        lamp_w,
                        [0.0, 0.0, 0.0, p.unlit],
                    ]),
                );
                // The pitch readout: in the margin to its left, in line with
                // (and as large as) the band captions; centered on the row,
                // with room above for the platter's line.
                let (lrect, px) = ([0.0, rect[1] - 2.0 * pitch, rect[0], 5.0 * pitch], 17.0 * unit);
                let key = format!("{}{lrect:?}{px}", sv.label);
                if key != self.strobe_text_key || self.strobe_text.is_none() {
                    self.strobe_text_key = key;
                    let img = crate::labels::build_strobe_label(sv.label, lrect, unit, px);
                    let old = self.strobe_text.take();
                    self.strobe_text = Some(self.upload_text(old, &img, &self.strobe_text_ubuf));
                }
                self.queue.write_buffer(&self.strobe_text_ubuf, 0, bytes(&[lrect, [0.0; 4], [0.0; 4]]));
                self.text_rects.strobe = lrect;
                (gap > 0.0).then_some(rect)
            }
            _ => None,
        };
        // Metronome: bottom margin, flush with the left margin, centered on
        // the same line as the card.
        let metro_rect = p.metro.and_then(|(cols, powered)| {
            let ch = self.canvas_size.1 as f32;
            let unit = ch / 2160.0;
            let bottom = [gonio_rect, Some(bar_rect), spec_rect, strip_rect]
                .iter()
                .flatten()
                .map(|r| r[1] + r[3])
                .fold(0.0, f32::max);
            let n = cols.len().min(64);
            // Its dots keep their on-screen size in a small window.
            let pitch = (15.0 * unit).max(METRO_MIN_PITCH / shown).round();
            let rows = 1.0;
            let (w, h) = (pitch * n as f32, pitch * rows);
            if ch - bottom < h + 24.0 * unit {
                return None;
            }
            let m = 0.06 * ch;
            let rect = [m.round(), (bottom + (ch - bottom - h) / 2.0).round(), w, h];
            self.queue.write_buffer(&self.metro_sbuf, 0, bytes(&cols[..n]));
            self.queue.write_buffer(
                &self.metro_ubuf,
                0,
                bytes(&[
                    rect,
                    [n as f32, 0.0, pitch, rows],
                    [line_px, p.grid as u32 as f32, powered as u32 as f32, 2.0],
                    [0.0; 4],
                    [0.0; 4],
                    [0.0; 4],
                    [0.0; 4],
                    lamp_w,
                    [0.0, 0.0, 0.0, p.unlit],
                ]),
            );
            Some(rect)
        });
        // File card: centered in the bottom margin, flush with the right margin.
        // In a small window it's drawn larger than its design size, so its
        // values stay at least CARD_MIN_PX tall on screen, as far as the
        // margin's height and the room beside the metronome allow.
        let card_rect = p.card.as_ref().and_then(|c| {
            if let Some(cp) = &compact {
                // Placed (and drawn at its size) by compact_layout.
                let rect = cp.card?;
                let rule = self.card_geom.1;
                let unit = self.canvas_size.1 as f32 / 2160.0;
                self.queue.write_buffer(
                    &self.card_ubuf,
                    0,
                    bytes(&[rect, [rect[0] + rule[0], rect[1] + rule[1], rule[2], line_px], [c.tape.unwrap_or(0.0), c.drag, (DRAG_PAD * unit * self.card_scale).min(0.03 * self.canvas_size.1 as f32), c.latch]]),
                );
                return Some(rect);
            }
            let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
            let unit = ch / 2160.0;
            let bottom = [gonio_rect, Some(bar_rect), spec_rect, strip_rect]
                .iter()
                .flatten()
                .map(|r| r[1] + r[3])
                .fold(0.0, f32::max);
            let m = 0.06 * ch;
            let step = |s: f32| ((s * 20.0).floor() / 20.0).max(1.0);
            let want = CARD_MIN_PX / (crate::card::VALUE_PX * unit * shown);
            // (2 px of slack: the card's image is rounded up to whole px, and
            // a card sized to fit exactly would then miss by a fraction and
            // be hidden.)
            let room = (ch - bottom - 24.0 * unit - 2.0) / (crate::card::HEIGHT * unit);
            let mut scale = step(want.min(room));
            self.update_card(c, scale);
            let metro_w = metro_rect.map_or(0.0, |r| r[2] + CARD_CLEAR * unit);
            let max_w = cw - 2.0 * m - metro_w;
            if self.card_geom.0[0] > max_w && scale > 1.0 {
                scale = step(scale * max_w / self.card_geom.0[0]);
                self.update_card(c, scale);
            }
            let ([w, h], rule) = self.card_geom;
            if ch - bottom < h + 24.0 * unit {
                return None;
            }
            let rect = [(cw - m - w).round(), (bottom + (ch - bottom - h) / 2.0).round(), w, h];
            self.queue.write_buffer(
                &self.card_ubuf,
                0,
                bytes(&[rect, [rect[0] + rule[0], rect[1] + rule[1], rule[2], line_px], [c.tape.unwrap_or(0.0), c.drag, (DRAG_PAD * unit * self.card_scale).min((ch - bottom - h) / 2.0 - 2.0).max(0.0), c.latch]]),
            );
            Some(rect)
        });
        let axis = match p.right {
            RightPanel::Spectrum => Some(crate::labels::Axis::Spectrum),
            RightPanel::Spectrogram => Some(crate::labels::Axis::Spectrogram),
            RightPanel::Bars => p.bars.as_ref().map(|b| crate::labels::Axis::Bars(b.res)),
            RightPanel::Scope => None,
        };
        // Return map: its axis labels are a text layer drawn with the card shader.
        let rmap_labels = match (p.left, gonio_rect) {
            (LeftPanel::ReturnMap, Some(rect)) => {
                let key = format!("{rect:?}");
                if key != self.rmap_text_key || self.rmap_text.is_none() {
                    self.rmap_text_key = key;
                    let unit = self.canvas_size.1 as f32 / 2160.0;
                    let img = crate::labels::build_return_map(rect, unit);
                    let old = self.rmap_text.take();
                    self.rmap_text = Some(self.upload_text(old, &img, &self.rmap_ubuf));
                }
                self.queue.write_buffer(&self.rmap_ubuf, 0, bytes(&[rect, [0.0; 4]]));
                p.grid
            }
            _ => false,
        };
        let art_on = match (&p.art, gonio_rect) {
            (Some(a), Some(rect)) => {
                self.update_art(a, rect);
                true
            }
            _ => false,
        };
        if let (Some(h), Some(rect)) = (&p.hist, gonio_rect) {
            self.update_hist_labels(h, rect);
            let unit = self.canvas_size.1 as f32 / 2160.0;
            let n = h.rows.len().min(crate::hist::ROWS);
            self.queue.write_buffer(&self.hist_sbuf, 0, bytes(&h.rows[..n]));
            self.queue.write_buffer(
                &self.hist_ubuf,
                0,
                bytes(&[
                    rect,
                    crate::hist::field(rect, unit),
                    [n as f32, crate::hist::DECADE_LO, crate::hist::DECADE_HI, p.grid as u32 as f32],
                    [line_px, (h.scale == crate::hist::Scale::Log) as u32 as f32, 0.0, 0.0],
                ]),
            );
        }
        // The instrument's labels (and the room the bars leave for them):
        // larger in compact mode, so they stay legible small.
        let text_unit = self.canvas_size.1 as f32 / 2160.0 * compact.as_ref().map_or(1.0, |c| c.text);
        if let (Some(b), Some(rect)) = (&p.bars, spec_rect) {
            use crate::rta::{DB_BOTTOM, DB_STEP, DB_TOP};
            let unit = text_unit;
            let n = b.bands.len().min(64);
            self.queue.write_buffer(&self.bars_sbuf, 0, bytes(&b.bands[..n]));
            // Segments keep a physical size, as the dots do: in a small
            // window, fewer and taller ones (3 or 6 dB each, still lit in
            // proportion) rather than dashes too thin to hold still.
            let field = crate::rta::field(rect, unit);
            let seg_px = |db: f32| field[3] * db / (DB_TOP - DB_BOTTOM) * shown;
            let step = [DB_STEP, 2.0 * DB_STEP, 4.0 * DB_STEP]
                .into_iter()
                .find(|&db| seg_px(db) >= BARS_MIN_SEGMENT_PX)
                .unwrap_or(4.0 * DB_STEP);
            self.queue.write_buffer(
                &self.bars_ubuf,
                0,
                bytes(&[
                    rect,
                    field,
                    [n as f32, DB_TOP, DB_BOTTOM, step],
                    [p.grid as u32 as f32, line_px, 0.0, 0.0],
                ]),
            );
        }
        if let (Some(axis), Some(rect)) = (axis, spec_rect) {
            self.update_labels(axis, rect, text_unit, p);
        }
        let scope_labels = match (&p.scope_text, spec_rect) {
            (Some(st), Some(rect)) if p.right == RightPanel::Scope && p.grid => {
                let key = format!("{st:?}{rect:?}");
                if key != self.scope_text_key || self.scope_text.is_none() {
                    self.scope_text_key = key;
                    let unit = self.canvas_size.1 as f32 / 2160.0;
                    let img = crate::labels::build_scope(rect, unit, WAVE_HEADROOM, &st.lanes, &st.readout, &st.trig);
                    let old = self.scope_text.take();
                    self.scope_text = Some(self.upload_text(old, &img, &self.scope_text_ubuf));
                }
                let left = crate::labels::SCOPE_LEFT * self.canvas_size.1 as f32 / 2160.0;
                let trect = [rect[0] - left, rect[1], rect[2] + left, rect[3]];
                self.queue.write_buffer(&self.scope_text_ubuf, 0, bytes(&[trect, [0.0; 4]]));
                self.text_rects.scope = trect;
                true
            }
            _ => false,
        };
        if let (Some(sg), Some(rect)) = (&p.spectrogram, spec_rect) {
            use crate::spectrogram::{COLS, ROWS, SILENT_DB};
            let row = |slot: usize| wgpu::TexelCopyTextureInfo {
                texture: &self.sg_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: slot as u32, z: 0 },
                aspect: wgpu::TextureAspect::All,
            };
            let layout = |rows: u32| wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROWS as u32 * 8),
                rows_per_image: Some(rows),
            };
            if sg.reset {
                if self.sg_blank.is_empty() {
                    self.sg_blank = vec![[SILENT_DB, 0.0]; ROWS * COLS];
                }
                let size = wgpu::Extent3d { width: ROWS as u32, height: COLS as u32, depth_or_array_layers: 1 };
                self.queue.write_texture(row(0), bytes(&self.sg_blank), layout(COLS as u32), size);
            }
            for (slot, cells) in sg.uploads {
                let size = wgpu::Extent3d { width: ROWS as u32, height: 1, depth_or_array_layers: 1 };
                self.queue.write_texture(row(*slot), bytes(cells), layout(1), size);
            }
            self.queue.write_buffer(
                &self.sg_ubuf,
                0,
                bytes(&[
                    rect,
                    [COLS as f32, ROWS as f32, sg.head as f32, sg.frac],
                    [sg.span_secs, p.db_range.0, p.db_range.1, p.grid as u32 as f32],
                    [line_px, p.exposure / 10.0, sg.now_secs, sg.grid_step],
                    [p.f_range.0, p.f_range.1, 0.35, 0.0],
                ]),
            );
        }
        let q = &self.queue;

        let g_size = GONIO_SIZE as f32;
        q.write_buffer(&self.beam_ubuf, 0, bytes(&[g_size, p.sigma, 1.0, g_size]));
        let (cw, ch) = (self.canvas_size.0 as f32, self.canvas_size.1 as f32);
        q.write_buffer(&self.scope_beam_ubuf, 0, bytes(&[cw, WAVE_SPOT_SIGMA * line_px, 1.0, ch]));
        let g = gonio_rect.unwrap_or([0.0; 4]);
        q.write_buffer(
            &self.gonio_ubuf,
            0,
            bytes(&[
                g,
                bar_rect,
                [p.corr, p.zoom, GONIO_SCALE, p.grid as u32 as f32],
                [p.exposure, line_px, 0.0, 0.0],
                [p.left as u32 as f32, POLAR_ORIGIN_Y, POLAR_RADIUS, 0.0],
            ]),
        );
        let s = spec_rect.unwrap_or([0.0; 4]);
        q.write_buffer(
            &self.spec_ubuf,
            0,
            bytes(&[
                s,
                [SPEC_COLS as f32, p.db_range.0, p.db_range.1, p.grid as u32 as f32],
                [p.f_range.0, p.f_range.1, line_px, 0.0],
            ]),
        );
        let n = p.spectrum.len().min(SPEC_COLS);
        q.write_buffer(&self.spec_sbuf, 0, bytes(&p.spectrum[..n]));
        let lanes = p.wave_lanes.clamp(1, MAX_WAVE_LANES);
        let wn = (p.wave.len() / lanes).min(WAVE_MAX_POINTS);
        let flag = |b: bool| b as u32 as f32;
        // The trace's reach per canvas column, so most of the panel skips
        // the shader's segment loop (see scope_bounds). Its reach as the
        // shader works it out, one segment more for rounding.
        let scope_cols = if p.right == RightPanel::Scope && spec_rect.is_some() && wn >= 2 && s[2].ceil() as usize <= SCOPE_BOUND_COLS {
            let dx = s[2] / (wn - 1) as f32;
            let reach = (((line_px * 4.0 + 1.0) / dx).ceil() as usize + 1).min(64) + 1;
            let cols = s[2].ceil() as usize;
            scope_bounds(&p.wave[..wn * lanes], lanes, dx, reach, cols, &mut self.scope_bounds);
            cols
        } else {
            0
        };
        q.write_buffer(
            &self.wave_ubuf,
            0,
            bytes(&[
                s,
                [wn as f32, p.wave_gain, flag(p.grid), line_px],
                [WAVE_HEADROOM, flag(p.envelope), flag(p.phosphor), p.exposure],
                [flag(p.mid_side), lanes as f32, scope_cols as f32, 0.0],
            ]),
        );
        if wn > 0 {
            q.write_buffer(&self.wave_sbuf, 0, bytes(&p.wave[..wn * lanes]));
        }
        if scope_cols > 0 {
            q.write_buffer(&self.wave_sbuf, (wn * lanes * 16) as u64, bytes(&self.scope_bounds));
        }

        // Waveform phosphor: the trace as beam segments in canvas pixels, each
        // carrying equal time, so steep edges draw faint and slow parts bright.
        let scope_visible = p.right == RightPanel::Scope && spec_rect.is_some();
        let scope_beam = p.phosphor && scope_visible && p.decay.is_some() && wn >= 2;
        self.scope_segments.clear();
        if scope_beam {
            let dx = s[2] / (wn - 1) as f32;
            let lane_h = s[3] / lanes as f32;
            let amp = lane_h * 0.5 * WAVE_HEADROOM * p.wave_gain;
            for lane in 0..lanes {
                let top = s[1] + lane as f32 * lane_h;
                let yc = top + lane_h * 0.5;
                let pt = |i: usize| {
                    let v = p.wave[i * lanes + lane][0];
                    [s[0] + i as f32 * dx, (yc - v * amp).clamp(top, top + lane_h)]
                };
                for i in 0..wn - 1 {
                    self.scope_segments.push(Segment {
                        a: pt(i),
                        b: pt(i + 1),
                        e: dx * WAVE_BEAM_ENERGY,
                        pan: 0.0,
                    });
                }
            }
            q.write_buffer(&self.scope_instance_buf, 0, bytes(&self.scope_segments));
        }

        // Letterbox the canvas into the window, preserving aspect.
        let (ww, wh) = (self.config.width as f32, self.config.height as f32);
        let aspect = self.canvas_size.0 as f32 / self.canvas_size.1 as f32;
        let (vw, vh) = if ww / wh > aspect { (wh * aspect, wh) } else { (ww, ww / aspect) };
        let (vx, vy) = (((ww - vw) / 2.0).floor(), ((wh - vh) / 2.0).floor());
        self.viewport = [vx, vy, vw, vh];
        self.ov_rect = ov_rect;
        self.frame_no = self.frame_no.wrapping_add(1);
        // The case's edge: two lines, each a logical pixel (whole screen px).
        let edge = if p.case { self.window.scale_factor().round().max(1.0) as f32 } else { 0.0 };
        let (edge_out, edge_in) = p.theme.case_edge();
        q.write_buffer(
            &self.present_ubuf,
            0,
            bytes(&[
                [vx, vy, vw, vh],
                [
                    (self.frame_no % 4096) as f32,
                    self.manual_srgb as u32 as f32,
                    self.canvas_size.0 as f32,
                    self.canvas_size.1 as f32,
                ],
                [p.theme.one_bit() as u32 as f32, (vh / BITMAP_LINES).floor().max(1.0), edge, 0.0],
                [edge_out[0], edge_out[1], edge_out[2], 0.0],
                [edge_in[0], edge_in[1], edge_in[2], 0.0],
            ]),
        );

        if let Some((_, w, h)) = &self.overlay {
            let m = 20.0;
            q.write_buffer(
                &self.overlay_ubuf,
                0,
                bytes(&[[m, m, *w as f32, *h as f32], [self.manual_srgb as u32 as f32, p.theme.one_bit() as u32 as f32, 0.0, 0.0]]),
            );
        }

        q.write_buffer(&self.theme_ubuf, 0, bytes(&p.theme.uniform()));
        let bg = p.theme.background();
        let clear_bg = wgpu::Color { r: bg[0] as f64, g: bg[1] as f64, b: bg[2] as f64, a: 1.0 };
        // Per-channel persistence: r fast, g slow (afterglow layer), b pan-weighted fast.
        let decay_color = |k: f32| {
            let slow = k.powf(1.0 / p.theme.after_decay());
            wgpu::Color { r: k as f64, g: slow as f64, b: k as f64, a: k as f64 }
        };

        let segs = &p.segments[p.segments.len().saturating_sub(MAX_SEGMENTS)..];
        if !segs.is_empty() {
            q.write_buffer(&self.instance_buf, 0, bytes(segs));
        }

        let mut enc = self.device.create_command_encoder(&Default::default());
        let pass = |enc: &mut wgpu::CommandEncoder, view, clear: Option<wgpu::Color>| {
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            })
            .forget_lifetime()
        };

        // 1. Beam accumulation.
        if p.clear_gonio || p.decay.is_some() {
            let clear = p.clear_gonio.then_some(wgpu::Color::TRANSPARENT);
            let mut rp = pass(&mut enc, &self.gonio_view, clear);
            if let (Some(k), Some(decay)) = (p.decay, &self.pipes.decay) {
                rp.set_pipeline(decay);
                rp.set_blend_constant(decay_color(k));
                rp.draw(0..3, 0..1);
            }
            if let (Some(beam), false) = (&self.pipes.beam, segs.is_empty()) {
                rp.set_pipeline(beam);
                rp.set_bind_group(0, &self.beam_bg, &[]);
                rp.set_vertex_buffer(0, self.instance_buf.slice(..));
                rp.draw(0..6, 0..segs.len() as u32);
            }
        }

        if p.clear_scope || scope_beam {
            let clear = p.clear_scope.then_some(wgpu::Color::TRANSPARENT);
            let mut rp = pass(&mut enc, &self.scope_view, clear);
            // The phosphor lives in the scope's panel (beam segments are
            // clamped to its lanes); a clear still takes the whole layer.
            if !p.clear_scope && spec_rect.is_some() {
                clip(&mut rp, s, self.canvas_size);
            }
            if let (true, Some(k), Some(decay)) = (scope_beam, p.decay, &self.pipes.decay) {
                rp.set_pipeline(decay);
                rp.set_blend_constant(decay_color(k));
                rp.draw(0..3, 0..1);
            }
            if let (Some(beam), false) = (&self.pipes.beam, self.scope_segments.is_empty()) {
                rp.set_pipeline(beam);
                rp.set_bind_group(0, &self.scope_beam_bg, &[]);
                rp.set_vertex_buffer(0, self.scope_instance_buf.slice(..));
                rp.draw(0..6, 0..self.scope_segments.len() as u32);
            }
        }

        // 2. Canvas.
        {
            let mut rp = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.canvas_view,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear_bg), store: wgpu::StoreOp::Store },
                        }),
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.smooth_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                    ],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            rp.set_bind_group(1, &self.theme_bg, &[]);
            let cs = self.canvas_size;
            // The left panel's layers (with the correlation meter under it).
            if let Some(g) = gonio_rect {
                clip(&mut rp, union(g, bar_rect), cs);
            }
            if let (Some(pipe), true) = (&self.pipes.gonio, gonio_rect.is_some()) {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.gonio_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((_, bg)), true) = (&self.pipes.card, &self.rmap_text, rmap_labels) {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some(bg), true) = (&self.pipes.art, &self.art_bg, art_on) {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
                if let (Some(card), Some((_, tbg))) = (&self.pipes.card, &self.art_text) {
                    rp.set_pipeline(card);
                    rp.set_bind_group(0, tbg, &[]);
                    rp.draw(0..3, 0..1);
                }
            }
            if let (Some(pipe), Some((_, lbg)), true) =
                (&self.pipes.hist, &self.hist_labels, p.hist.is_some() && gonio_rect.is_some())
            {
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.hist_bg, &[]);
                rp.set_bind_group(2, lbg, &[]);
                rp.draw(0..3, 0..1);
            }
            let (right_pipe, right_bg) = match p.right {
                RightPanel::Spectrum => (&self.pipes.spectrum, &self.spec_bg),
                RightPanel::Scope => (&self.pipes.wave, &self.wave_bg),
                RightPanel::Spectrogram => (&self.pipes.spectrogram, &self.sg_bg),
                RightPanel::Bars => (&self.pipes.bars, &self.bars_bg),
            };
            let labels_ready = p.right == RightPanel::Scope || self.labels.is_some();
            let labels_ready = labels_ready && (p.right != RightPanel::Bars || p.bars.is_some());
            if let (Some(pipe), Some(r), true) = (right_pipe, spec_rect, labels_ready) {
                clip(&mut rp, r, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, right_bg, &[]);
                if let (true, Some((_, lbg))) = (p.right != RightPanel::Scope, &self.labels) {
                    rp.set_bind_group(2, lbg, &[]);
                }
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some(r)) = (&self.pipes.overview, ov_rect) {
                clip(&mut rp, r, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.ov_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some(r)) = (&self.pipes.overview, strobe_rect) {
                clip(&mut rp, r, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.strobe_bg, &[]);
                rp.draw(0..3, 0..1);
                if let (Some(card), Some((_, tbg))) = (&self.pipes.card, &self.strobe_text) {
                    clip(&mut rp, self.text_rects.strobe, cs);
                    rp.set_pipeline(card);
                    rp.set_bind_group(0, tbg, &[]);
                    rp.draw(0..3, 0..1);
                }
            }
            if let (Some(pipe), Some(r)) = (&self.pipes.overview, metro_rect) {
                clip(&mut rp, r, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.metro_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((_, bg)), true) = (&self.pipes.card, &self.scope_text, scope_labels) {
                clip(&mut rp, self.text_rects.scope, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
            let band_labels = ov_rect.is_some() && p.overview.as_ref().is_some_and(|o| o.bands && !o.wave);
            if let (Some(pipe), Some((_, bg)), true) = (&self.pipes.card, &self.ov_text, band_labels) {
                clip(&mut rp, self.text_rects.lanes, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((_, bg)), Some(r)) = (&self.pipes.card, &self.card_text, card_rect) {
                // (The most its border glow reaches past it: see the card's pad.)
                let card_pad = DRAG_PAD * self.canvas_size.1 as f32 / 2160.0 * self.card_scale;
                clip(&mut rp, [r[0] - card_pad, r[1] - card_pad, r[2] + 2.0 * card_pad, r[3] + 2.0 * card_pad], cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((_, bg)), Some(r)) =
                (&self.pipes.meters, &self.meter_text, strip_rect)
            {
                clip(&mut rp, r, cs);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
        }

        // 3. Present.
        {
            let mut rp = pass(&mut enc, &target, Some(wgpu::Color::BLACK));
            if let Some(pipe) = &self.pipes.present {
                rp.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, &self.present_bg, &[]);
                rp.draw(0..3, 0..1);
            }
            if let (Some(pipe), Some((bg, _, _))) = (&self.pipes.overlay, &self.overlay) {
                rp.set_viewport(0.0, 0.0, ww, wh, 0.0, 1.0);
                rp.set_pipeline(pipe);
                rp.set_bind_group(0, bg, &[]);
                rp.draw(0..3, 0..1);
            }
        }

        self.queue.submit([enc.finish()]);
        let t2 = std::time::Instant::now();
        frame.present();
        let ms = |d: std::time::Duration| d.as_secs_f32() * 1000.0;
        self.timing = FrameTiming { acquire: ms(t1 - t0), encode: ms(t2 - t1), present: ms(t2.elapsed()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bounds hold every point the shader's loop reads from anywhere in
    /// each column, wherever the panel sits on the pixel grid.
    #[test]
    fn scope_bounds_cover_the_loop() {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        for &(n, width, lw) in &[(8192usize, 1390.0f32, 2.0f32), (2048, 2780.0, 2.0), (1024, 700.0, 1.0), (300, 2000.0, 3.0)] {
            let lanes = 2;
            let pts: Vec<[f32; 4]> = (0..n * lanes).map(|_| [rnd(), rnd(), rnd(), 0.0]).collect();
            let dx = width / (n - 1) as f32;
            let shader_reach = (((lw * 4.0 + 1.0) / dx).ceil() as usize + 1).min(64);
            let cols = width.ceil() as usize;
            let mut out = Vec::new();
            scope_bounds(&pts, lanes, dx, shader_reach + 1, cols, &mut out);
            for lane in 0..lanes {
                for c in 0..cols {
                    let b = out[lane * cols + c];
                    // Pixel centres across the column, as the shader sees them.
                    for k in 0..8 {
                        let fi = (c as f32 + k as f32 / 8.0) / dx;
                        let i0 = fi.floor() as i64;
                        for i in (i0 - shader_reach as i64)..=(i0 + shader_reach as i64 + 1) {
                            if i < 0 || i >= n as i64 {
                                continue;
                            }
                            let v = pts[i as usize * lanes + lane];
                            assert!(v[0] >= b[0] && v[0] <= b[1], "trace outside at col {c}");
                            assert!(v[1].min(v[2]) >= b[2] && v[1].max(v[2]) <= b[3], "envelope outside at col {c}");
                        }
                    }
                }
            }
        }
    }
}

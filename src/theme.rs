//! Display themes. Each one models a real display technology: its colors
//! (approximating the actual emission or ink) and how it responds to signal.
//! Themes never change geometry, scales, or brightness ordering.
//!
//! All colors are linear RGB. For the emissive themes they are emitted light;
//! for Plotter they are ink transmittance (the fraction of light an ink layer
//! lets through), applied multiplicatively as in the Beer-Lambert law.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    /// Modern lab analyzer: cool, neutral; hot traces go white.
    Ice,
    /// Green phosphor of classic analog scopes (~530 nm). Stays green when hot.
    P31,
    /// Two-layer radar phosphor: fast blue-white flash, slow yellow-green
    /// afterglow. Hue encodes the age of the signal.
    P7,
    /// Channel color coding, RCA convention: right red, left blue. The
    /// goniometer beam's hue follows stereo position.
    StereoPair,
    /// Amber gas discharge: narrow-band, deepens rather than whitening.
    Sodium,
    /// Pen plotter on slate-grey chart paper: ink absorbs instead of emitting, so
    /// overlapping strokes darken. Peak hold is drawn with a red pen.
    Plotter,
    /// A 1-bit bitmap display, white on black: every pixel fully on or off,
    /// greys shown as the share of pixels lit (ordered dithering, its pixel
    /// a 1080-line display's), the way such screens showed them.
    Bitmap,
}

pub const ALL: [Theme; 7] =
    [Theme::Ice, Theme::P31, Theme::P7, Theme::StereoPair, Theme::Sodium, Theme::Plotter, Theme::Bitmap];

struct Spec {
    bg: [f32; 3],
    panel: [f32; 3],
    grid: [f32; 3],
    trace: [f32; 3],
    hot: [f32; 3],
    /// Signal level (0-1, after tone mapping) where the hot color takes over.
    hot_start: f32,
    /// Slow phosphor layer (P7): color, weight, and decay time multiplier.
    after: [f32; 3],
    after_weight: f32,
    after_decay: f32,
    left: [f32; 3],
    right: [f32; 3],
    peak: [f32; 3],
    neg: [f32; 3],
    ink: bool,
    stereo_hue: bool,
    /// The channels themselves wear `left` and `right` (the scope's two
    /// lanes, the L / R meter bars), and nothing else does, as on a colour
    /// scope or a two-pen recorder: a hue apart at the same perceived
    /// lightness (OKLab L), so neither reads louder.
    channel_hue: bool,
    /// Band overview lanes (low, mid, high). Single-color phosphors separate
    /// them by brightness; themes with more than one emitter or ink use
    /// their own colors (P7's two phosphor layers, Stereo Pair's red and
    /// blue, Plotter's red, black and blue pens as on a multi-pen chart
    /// recorder).
    bands: [[f32; 3]; 3],
}

impl Theme {
    pub fn next(self) -> Self {
        let i = ALL.iter().position(|t| *t == self).unwrap_or(0);
        ALL[(i + 1) % ALL.len()]
    }

    pub fn name(self) -> &'static str {
        match self {
            Theme::Ice => "Ice",
            Theme::P31 => "P31",
            Theme::P7 => "P7",
            Theme::StereoPair => "Stereo Pair",
            Theme::Sodium => "Sodium",
            Theme::Plotter => "Plotter",
            Theme::Bitmap => "Bitmap",
        }
    }

    fn spec(self) -> Spec {
        let none = [0.0; 3];
        match self {
            Theme::Ice => {
                let trace = [0.55, 0.85, 1.0];
                Spec {
                    bg: [0.0035, 0.0042, 0.0055],
                    panel: [0.006, 0.0075, 0.010],
                    grid: [0.60, 0.67, 0.75],
                    trace,
                    hot: [1.0, 1.0, 1.0],
                    hot_start: 0.55,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    // Left the trace's ice; right turned toward lavender
                    // (Stereo Pair's L blue / R red, at a whisper), clear of
                    // the band colours, at the same OKLab lightness (0.923).
                    left: trace,
                    right: [0.76, 0.765, 1.0],
                    peak: [0.41, 0.43, 0.45],
                    neg: [1.0, 0.45, 0.30],
                    ink: false,
                    stereo_hue: false,
                    channel_hue: true,
                    // The bands for legibility: the bass warm (a soft coral,
                    // of the warning colour's family but gentler), the mids
                    // white, the highs a clear blue (the deep one Ice's lows
                    // had), so each reads apart at a glance.
                    bands: [[1.0, 0.50, 0.44], [1.0, 1.0, 1.0], [0.20, 0.42, 1.0]],
                }
            }
            Theme::P31 => {
                let trace = [0.13, 1.0, 0.36];
                Spec {
                    bg: [0.0015, 0.0035, 0.0022],
                    panel: [0.0028, 0.0065, 0.0040],
                    grid: [0.36, 0.62, 0.46],
                    trace,
                    hot: [0.72, 1.0, 0.78],
                    hot_start: 0.75,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    left: trace,
                    right: trace,
                    peak: [0.20, 0.48, 0.30],
                    neg: [0.95, 0.62, 0.18],
                    ink: false,
                    stereo_hue: false,
                    channel_hue: false,
                    bands: [[0.06, 0.62, 0.22], trace, [0.72, 1.0, 0.78]],
                }
            }
            Theme::P7 => {
                let trace = [0.50, 0.66, 1.0];
                Spec {
                    bg: [0.0028, 0.0032, 0.0030],
                    panel: [0.0045, 0.0055, 0.0048],
                    grid: [0.52, 0.60, 0.54],
                    trace,
                    hot: [0.92, 0.95, 1.0],
                    hot_start: 0.6,
                    after: [0.62, 0.86, 0.10],
                    after_weight: 0.18,
                    after_decay: 4.0,
                    left: trace,
                    right: trace,
                    peak: [0.45, 0.58, 0.20],
                    neg: [1.0, 0.50, 0.30],
                    ink: false,
                    stereo_hue: false,
                    channel_hue: false,
                    bands: [[0.62, 0.86, 0.10], trace, [0.92, 0.95, 1.0]],
                }
            }
            Theme::StereoPair => {
                let trace = [0.86, 0.86, 0.89];
                Spec {
                    bg: [0.0038, 0.0038, 0.0042],
                    panel: [0.0062, 0.0062, 0.0070],
                    grid: [0.62, 0.62, 0.66],
                    trace,
                    hot: [1.0, 1.0, 1.0],
                    hot_start: 0.65,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    left: [0.40, 0.58, 1.0],
                    right: [1.0, 0.38, 0.34],
                    peak: [0.45, 0.45, 0.48],
                    neg: [1.0, 0.72, 0.25],
                    ink: false,
                    stereo_hue: true,
                    channel_hue: false,
                    bands: [[1.0, 0.38, 0.34], trace, [0.40, 0.58, 1.0]],
                }
            }
            Theme::Sodium => {
                let trace = [1.0, 0.50, 0.07];
                Spec {
                    bg: [0.0040, 0.0024, 0.0010],
                    panel: [0.0068, 0.0040, 0.0016],
                    grid: [0.58, 0.38, 0.18],
                    trace,
                    hot: [1.0, 0.36, 0.03],
                    hot_start: 0.6,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    left: trace,
                    right: trace,
                    peak: [0.50, 0.28, 0.10],
                    neg: [1.0, 0.18, 0.05],
                    ink: false,
                    stereo_hue: false,
                    channel_hue: false,
                    bands: [[1.0, 0.36, 0.03], trace, [1.0, 0.80, 0.45]],
                }
            }
            Theme::Plotter => {
                // Transmittances: blue-black drafting ink, deep teal printed
                // grid, red pen for peak hold and negative correlation.
                let ink = [0.10, 0.13, 0.22];
                Spec {
                    // Slate-grey paper (~70% sRGB on the panels), kept well
                    // below white so the light theme doesn't glare.
                    bg: [0.300, 0.328, 0.361],
                    panel: [0.402, 0.434, 0.467],
                    grid: [0.05, 0.22, 0.24],
                    trace: ink,
                    hot: ink,
                    hot_start: 1.0,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    // A two-pen recorder: the blue-black ink for left, an
                    // oxblood for right, as dark (OKLab L 0.508).
                    left: ink,
                    right: [0.25, 0.092, 0.076],
                    peak: [0.85, 0.22, 0.18],
                    neg: [0.85, 0.22, 0.18],
                    ink: true,
                    stereo_hue: false,
                    channel_hue: true,
                    bands: [[0.85, 0.22, 0.18], ink, [0.16, 0.34, 0.85]],
                }
            }
            Theme::Bitmap => {
                // Rendered in greys like a single-color phosphor (bands and
                // levels by brightness), then each pixel set on or off at
                // presentation. Panels share the black: a faint panel tint
                // would dither to stray dots.
                let white = [1.0, 1.0, 1.0];
                Spec {
                    bg: none,
                    panel: none,
                    grid: [0.70, 0.70, 0.70],
                    trace: white,
                    hot: white,
                    hot_start: 1.0,
                    after: none,
                    after_weight: 0.0,
                    after_decay: 1.0,
                    left: white,
                    right: white,
                    peak: [0.42, 0.42, 0.42],
                    neg: white,
                    ink: false,
                    stereo_hue: false,
                    channel_hue: false,
                    bands: [[0.40, 0.40, 0.40], [0.70, 0.70, 0.70], white],
                }
            }
        }
    }

    /// A monochrome display: the album art shows as its brightness in the
    /// phosphor's own light, as a green-screen monitor showed any picture
    /// (P7 with its afterglow: a replaced cover lingers as a ghost).
    pub fn mono_art(self) -> bool {
        matches!(self, Theme::P31 | Theme::P7)
    }

    /// 1-bit: pixels set fully on or off at presentation (see Bitmap).
    pub fn one_bit(self) -> bool {
        self == Theme::Bitmap
    }

    /// Theme uniform for the shaders (matches `Theme` in shaders/common.wgsl).
    pub fn uniform(self) -> [[f32; 4]; 14] {
        let s = self.spec();
        let v = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];
        [
            v(s.bg, 0.0),
            v(s.panel, 0.0),
            v(s.grid, 0.0),
            v(s.trace, 0.0),
            v(s.hot, s.hot_start),
            v(s.after, s.after_weight),
            v(s.left, s.channel_hue as u32 as f32),
            v(s.right, 0.0),
            v(s.peak, 0.0),
            v(s.neg, 0.0),
            [s.ink as u32 as f32, s.stereo_hue as u32 as f32, self.one_bit() as u32 as f32, self.mono_art() as u32 as f32],
            v(s.bands[0], 0.0),
            v(s.bands[1], 0.0),
            v(s.bands[2], 0.0),
        ]
    }

    pub fn background(self) -> [f32; 3] {
        self.spec().bg
    }

    /// The case's edge, when the window has no frame of its own (popped
    /// out): the canvas's background is already the chassis the screens
    /// are set into, so it only needs finishing. An outer line darker
    /// than anything around it, to part it from a bright desktop, and a
    /// hairline inside lifted a little from the chassis, to part it from
    /// a dark one: an edge, the same on all four sides (no light falling
    /// from anywhere), quieter than the panels' own rims. Linear.
    pub fn case_edge(self) -> ([f32; 3], [f32; 3]) {
        let s = self.spec();
        if s.ink {
            // Slate board: a dark rule, then the board a shade lighter.
            (s.bg.map(|v| v * 0.12), s.bg.map(|v| v * 1.25))
        } else {
            // Black, then the chassis lit by a little of the grid's light
            // (1-bit: half its pixels on, see present.wgsl).
            ([0.0; 3], std::array::from_fn(|i| s.bg[i] + s.grid[i] * 0.03))
        }
    }

    /// Slow phosphor layer decay time, as a multiple of the persistence setting.
    pub fn after_decay(self) -> f32 {
        self.spec().after_decay
    }
}

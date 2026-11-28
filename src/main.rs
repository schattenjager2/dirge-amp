mod analysis;
mod audio;
mod render;
mod scope;
mod text;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use analysis::Spectrum;
use audio::{Player, Track};
use render::{FrameParams, LayoutMode, Renderer, RightPanel, Segment};
use scope::{Acquisition, Lanes, Scope, ScopeParams};

const HELP: &str = "\
dirge-viz — drop a WAV / MP3 / FLAC onto the window (or pass a path)

  space        play / pause          left/right   seek 5 s (shift: 30 s)
  home         back to start         tab          layout: both / left / right
  w            right panel: spectrum / waveform scope
  b            scope timebase 5 / 10 / 20 / 50 / 100 ms
  r            scope trigger: free-run / triggered
  a / A        acquisition: sample / average / envelope; A: depth 4-256 sweeps
  m            scope lanes: L/R or mid/side
  c            scope CRT phosphor (beam + persistence)
  up/down      beam brightness       z            zoom 1x / 2x / 4x (both scopes)
  p            persistence           t            spectrum tilt 0 / 3 / 4.5 dB/oct
  o            smoothing off / 1/24 / 1/12 / 1/6 octave
  g            grid on/off           f            fullscreen
  [ / ]        visual sync -/+ 5 ms  esc          quit
  i            show / hide on-screen help
";

const UPSAMPLE: f64 = 4.0;
const PERSISTENCE: [f32; 4] = [0.015, 0.035, 0.100, 0.300];
const ZOOM: [f32; 3] = [1.0, 2.0, 4.0];
const TIMEBASE_MS: [f64; 5] = [5.0, 10.0, 20.0, 50.0, 100.0];
const DEPTH: [u32; 4] = [4, 16, 64, 256];
const TILT: [f32; 3] = [0.0, 3.0, 4.5];
const SMOOTHING: [f32; 4] = [0.0, 1.0 / 24.0, 1.0 / 12.0, 1.0 / 6.0];
const SMOOTHING_NAME: [&str; 4] = ["off", "1/24", "1/12", "1/6"];

struct Knobs {
    exposure: f32,
    persistence: usize,
    zoom: usize,
    tilt: usize,
    smoothing: usize,
    grid: bool,
    layout: LayoutMode,
    right: RightPanel,
    timebase: usize,
    trigger: bool,
    acquisition: Acquisition,
    depth: usize,
    lanes: Lanes,
    phosphor: bool,
    sync_ms: f64,
    help: bool,
}

struct App {
    canvas: (u32, u32),
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    player: Option<Player>,
    loading: Option<(String, Receiver<Result<Track, String>>)>,
    pending_path: Option<PathBuf>,
    spectrum: Spectrum,
    spec_cols: Vec<[f32; 2]>,
    scope: Scope,
    /// Settings the waveform phosphor image was drawn with; a change clears it.
    scope_sig: Option<(LayoutMode, Lanes, usize, usize, bool)>,
    segments: Vec<Segment>,
    last_pos: f64,
    last_pt: Option<[f32; 2]>,
    clear_gonio: bool,
    last_frame: Instant,
    last_title: Instant,
    last_reload_check: Instant,
    mods: ModifiersState,
    k: Knobs,
    /// Rows currently rasterized into the help overlay (empty = hidden).
    help_shown: Vec<(String, String)>,
    /// DIRGE_STATS=1: print frame timing every 2 s.
    stats: Option<(Instant, u32, f32, f32)>,
}

impl App {
    fn new(canvas: (u32, u32), path: Option<PathBuf>) -> Self {
        Self {
            canvas,
            window: None,
            renderer: None,
            player: None,
            loading: None,
            pending_path: path,
            spectrum: Spectrum::new(8192, 4, render::SPEC_COLS),
            spec_cols: vec![[analysis::DB_BOTTOM; 2]; render::SPEC_COLS],
            scope: Scope::default(),
            scope_sig: None,
            segments: Vec::with_capacity(render::MAX_SEGMENTS),
            last_pos: 0.0,
            last_pt: None,
            clear_gonio: true,
            last_frame: Instant::now(),
            last_title: Instant::now(),
            last_reload_check: Instant::now(),
            mods: ModifiersState::empty(),
            help_shown: Vec::new(),
            stats: std::env::var_os("DIRGE_STATS").map(|_| (Instant::now(), 0, 0.0, 0.0)),
            k: Knobs {
                exposure: 10.0,
                persistence: 1,
                zoom: 0,
                tilt: 2,
                smoothing: 0,
                grid: true,
                layout: LayoutMode::Both,
                right: RightPanel::Spectrum,
                timebase: 2,
                trigger: false,
                acquisition: Acquisition::Sample,
                depth: 1,
                lanes: Lanes::LeftRight,
                phosphor: false,
                sync_ms: 0.0,
                help: false,
            },
        }
    }

    fn load(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        eprintln!("loading {}", path.display());
        std::thread::spawn(move || {
            let _ = tx.send(audio::decode(&path));
        });
        self.loading = Some((name, rx));
    }

    fn poll_loading(&mut self) {
        let Some((_, rx)) = &self.loading else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.loading = None;
        match result {
            Ok(track) => {
                eprintln!(
                    "{}: {} Hz, {:.1} s",
                    track.name,
                    track.sample_rate,
                    track.duration_secs()
                );
                self.player = None; // stop the old stream before opening a new one
                match Player::new(Arc::new(track)) {
                    Ok(p) => {
                        self.player = Some(p);
                        self.spectrum.reset();
                        self.last_pos = 0.0;
                        self.last_pt = None;
                        self.clear_gonio = true;
                        self.scope.reset();
                        self.scope_sig = None;
                    }
                    Err(e) => eprintln!("audio output failed: {e}"),
                }
            }
            Err(e) => eprintln!("could not load file: {e}"),
        }
    }

    fn key(&mut self, ev: &KeyEvent, el: &ActiveEventLoop) {
        let shift = self.mods.shift_key();
        let seek = |p: &Player, secs: f64| {
            let sr = p.track.sample_rate as f64;
            p.seek_to(p.audible_pos() + secs * sr);
        };
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => el.exit(),
            Key::Named(NamedKey::Space) => {
                if let Some(p) = &self.player {
                    if !p.is_playing() && p.audible_pos() >= p.track.frames() as f64 - 1.0 {
                        p.seek_to(0.0);
                    }
                    p.toggle_pause();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(p) = &self.player {
                    seek(p, if shift { 30.0 } else { 5.0 })
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(p) = &self.player {
                    seek(p, if shift { -30.0 } else { -5.0 })
                }
            }
            Key::Named(NamedKey::Home) => {
                if let Some(p) = &self.player {
                    p.seek_to(0.0)
                }
            }
            Key::Named(NamedKey::ArrowUp) => self.k.exposure *= 1.25,
            Key::Named(NamedKey::ArrowDown) => self.k.exposure /= 1.25,
            Key::Named(NamedKey::Tab) => self.k.layout = self.k.layout.next(),
            Key::Character(c) => self.command(c.as_str()),
            _ => {}
        }
    }

    /// Single-character controls (also used by DIRGE_KEYS for testing).
    fn command(&mut self, c: &str) {
        match c {
            "f" => {
                if let Some(w) = &self.window {
                    let fs = w.fullscreen().is_some();
                    w.set_fullscreen((!fs).then_some(Fullscreen::Borderless(None)));
                    w.set_cursor_visible(fs);
                }
            }
            "g" => self.k.grid = !self.k.grid,
            "i" => self.k.help = !self.k.help,
            "z" => {
                self.k.zoom = (self.k.zoom + 1) % ZOOM.len();
                self.clear_gonio = true;
            }
            "p" => self.k.persistence = (self.k.persistence + 1) % PERSISTENCE.len(),
            "t" => {
                self.k.tilt = (self.k.tilt + 1) % TILT.len();
                self.spectrum.reset();
            }
            "w" => {
                self.k.right = match self.k.right {
                    RightPanel::Spectrum => RightPanel::Scope,
                    RightPanel::Scope => RightPanel::Spectrum,
                }
            }
            "b" => self.k.timebase = (self.k.timebase + 1) % TIMEBASE_MS.len(),
            "r" => self.k.trigger = !self.k.trigger,
            "a" => self.k.acquisition = self.k.acquisition.next(),
            "A" => self.k.depth = (self.k.depth + 1) % DEPTH.len(),
            "m" => {
                self.k.lanes = match self.k.lanes {
                    Lanes::LeftRight => Lanes::MidSide,
                    Lanes::MidSide => Lanes::LeftRight,
                }
            }
            "c" => self.k.phosphor = !self.k.phosphor,
            "o" => self.k.smoothing = (self.k.smoothing + 1) % SMOOTHING.len(),
            "[" => self.k.sync_ms -= 5.0,
            "]" => self.k.sync_ms += 5.0,
            _ => {}
        }
    }

    /// Build this frame's beam path: every sub-sample from where the last frame
    /// stopped up to the current position, so no audio is skipped.
    fn trace_beam(&mut self, track: &Track, pos: f64) -> bool {
        self.segments.clear();
        let sr = track.sample_rate as f64;
        let delta = pos - self.last_pos;
        if delta == 0.0 {
            return false;
        }
        let mut start = self.last_pos;
        if !(0.0..=0.25 * sr).contains(&delta) {
            // Seek or stall: start fresh from one frame's worth of audio.
            start = (pos - sr / 60.0).max(0.0);
            self.last_pt = None;
        }
        let g = render::GONIO_SIZE as f32;
        let unit = ZOOM[self.k.zoom] * render::GONIO_SCALE * g;
        let map = |(l, r): (f32, f32)| {
            let (x, y) = ((r - l) * 0.5, (l + r) * 0.5);
            [g * 0.5 + x * unit, g * 0.5 - y * unit]
        };
        // Energy per segment, normalized so brightness doesn't depend on sample rate.
        let e = (48_000.0 / (sr * UPSAMPLE)) as f32;
        // Sub-sample grid is anchored to absolute track time, so the path is
        // identical regardless of frame timing.
        let mut k = (start * UPSAMPLE).floor() as i64 + 1;
        let k_end = (pos * UPSAMPLE).floor() as i64;
        let mut prev = self.last_pt.unwrap_or_else(|| map(analysis::sample_at(track, start)));
        while k <= k_end {
            let p = map(analysis::sample_at(track, k as f64 / UPSAMPLE));
            self.segments.push(Segment { a: prev, b: p, e });
            prev = p;
            k += 1;
        }
        self.last_pt = Some(prev);
        self.last_pos = pos;
        true
    }

    fn frame(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        self.poll_loading();

        if now.duration_since(self.last_reload_check) > Duration::from_millis(300) {
            self.last_reload_check = now;
            if let Some(r) = &mut self.renderer {
                r.check_reload();
            }
        }

        let t_analysis = Instant::now();
        let mut corr = 0.0;
        let mut advanced = false;
        if let Some(player) = &self.player {
            let track = player.track.clone();
            let sr = track.sample_rate as f64;
            let pos = (player.audible_pos() - self.k.sync_ms / 1000.0 * sr).max(0.0);
            advanced = self.trace_beam(&track, pos);
            self.spectrum.tilt = TILT[self.k.tilt];
            self.spectrum.smoothing = SMOOTHING[self.k.smoothing];
            self.spectrum.update(&track, pos, dt);
            corr = analysis::correlation(&track, pos, (sr * 0.1) as usize);
            if self.k.right == RightPanel::Scope && self.k.layout != LayoutMode::Gonio {
                let span = TIMEBASE_MS[self.k.timebase] / 1000.0 * sr;
                let n = ((span * 2.0) as usize).clamp(1024, render::WAVE_MAX_POINTS);
                let params = ScopeParams {
                    span,
                    points: n,
                    trigger: self.k.trigger,
                    lanes: self.k.lanes,
                    acquisition: self.k.acquisition,
                    depth: DEPTH[self.k.depth],
                };
                self.scope.update(&track, pos, &params);
            }
        }
        for (c, (cur, pk)) in
            self.spec_cols.iter_mut().zip(self.spectrum.current.iter().zip(&self.spectrum.peak))
        {
            *c = [*cur, *pk];
        }

        self.sync_help();
        let sig = (self.k.layout, self.k.lanes, self.k.zoom, self.k.timebase, self.k.phosphor);
        let clear_scope = self.scope_sig != Some(sig);
        self.scope_sig = Some(sig);
        let params = FrameParams {
            segments: &self.segments,
            decay: advanced.then(|| (-dt / PERSISTENCE[self.k.persistence]).exp()),
            clear_gonio: std::mem::take(&mut self.clear_gonio),
            sigma: 2.5,
            exposure: self.k.exposure,
            zoom: ZOOM[self.k.zoom],
            corr,
            spectrum: &self.spec_cols,
            db_range: (analysis::DB_TOP, analysis::DB_BOTTOM),
            f_range: (analysis::F_MIN, analysis::F_MAX),
            grid: self.k.grid,
            layout: self.k.layout,
            right: self.k.right,
            wave: &self.scope.out,
            wave_gain: ZOOM[self.k.zoom],
            envelope: self.k.acquisition == Acquisition::Envelope,
            phosphor: self.k.phosphor,
            clear_scope,
        };
        let analysis_ms = t_analysis.elapsed().as_secs_f32() * 1000.0;
        if let Some(r) = &mut self.renderer {
            r.render(&params);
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

    fn help_rows(&self) -> Vec<(String, String)> {
        let k = &self.k;
        let on = |b: bool| if b { "on" } else { "off" };
        [
            ("space", "play / pause".to_string()),
            ("← →", "seek 5 s  (shift: 30 s)".into()),
            ("home", "back to start".into()),
            ("tab", format!("layout        {}", match k.layout {
                LayoutMode::Both => "both",
                LayoutMode::Gonio => "left only",
                LayoutMode::Right => "right only",
            })),
            ("w", format!("right panel   {}", match k.right {
                RightPanel::Spectrum => "spectrum",
                RightPanel::Scope => "waveform",
            })),
            ("", "".into()),
            ("↑ ↓", format!("brightness    {:.1}", k.exposure)),
            ("p", format!("persistence   {:.0} ms", PERSISTENCE[k.persistence] * 1000.0)),
            ("z", format!("zoom          {}x", ZOOM[k.zoom])),
            ("b", format!("timebase      {} ms", TIMEBASE_MS[k.timebase])),
            ("r", format!("trigger       {}", if k.trigger { "on" } else { "free-run" })),
            ("a A", format!("acquisition   {}", match k.acquisition {
                Acquisition::Sample => "sample".to_string(),
                Acquisition::Average => format!("average ×{}", DEPTH[k.depth]),
                Acquisition::Envelope => format!("envelope ×{}", DEPTH[k.depth]),
            })),
            ("m", format!("lanes         {}", match k.lanes {
                Lanes::LeftRight => "L / R",
                Lanes::MidSide => "mid / side",
            })),
            ("c", format!("phosphor      {}", on(k.phosphor))),
            ("t", format!("tilt          {} dB/oct", TILT[k.tilt])),
            ("o", format!("smoothing     {}", SMOOTHING_NAME[k.smoothing])),
            ("g", format!("grid          {}", on(k.grid))),
            ("[ ]", format!("sync          {:+.0} ms", k.sync_ms)),
            ("", "".into()),
            ("f", "fullscreen".into()),
            ("i", "hide this help".into()),
            ("esc", "quit".into()),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b))
        .collect()
    }

    fn sync_help(&mut self) {
        let want = if self.k.help { self.help_rows() } else { Vec::new() };
        if want == self.help_shown {
            return;
        }
        let px = 14.0 * self.window.as_ref().map_or(1.0, |w| w.scale_factor()) as f32;
        if let Some(r) = &mut self.renderer {
            let img = (!want.is_empty()).then(|| text::rasterize(&want, px));
            r.set_overlay(img.as_ref());
        }
        self.help_shown = want;
    }

    fn update_title(&self) {
        let Some(w) = &self.window else { return };
        let mmss = |s: f64| format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64);
        let title = if let Some((name, _)) = &self.loading {
            format!("dirge-viz · loading {name}…")
        } else if let Some(p) = &self.player {
            let sr = p.track.sample_rate as f64;
            format!(
                "dirge-viz · {} · {} / {}{} · sync {:+.0} ms · persist {:.0} ms · {}",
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
                        if self.k.trigger { "triggered" } else { "free-run" }
                    ),
                },
            )
        } else {
            "dirge-viz · drop an audio file here".into()
        };
        w.set_title(&title);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("dirge-viz")
            .with_inner_size(LogicalSize::new(1600.0, 900.0));
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        match Renderer::new(window.clone(), self.canvas) {
            Ok(r) => self.renderer = Some(r),
            Err(e) => {
                eprintln!("renderer init failed: {e}");
                el.exit();
                return;
            }
        }
        self.window = Some(window);
        if let Ok(keys) = std::env::var("DIRGE_KEYS") {
            keys.split_whitespace().for_each(|k| self.command(k));
        }
        if let Some(p) = self.pending_path.take() {
            self.load(p);
        }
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
            WindowEvent::DroppedFile(path) => self.load(path),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(&event, el)
            }
            WindowEvent::RedrawRequested => self.frame(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}

fn main() {
    let mut canvas = (3840, 2160);
    let mut path = None;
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
            "-h" | "--help" => {
                print!("{HELP}\nusage: dirge-viz [--canvas WxH] [FILE]\n");
                return;
            }
            _ => path = Some(PathBuf::from(a)),
        }
    }
    eprint!("{HELP}");
    let el = EventLoop::new().expect("event loop");
    el.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(canvas, path);
    el.run_app(&mut app).expect("run");
}

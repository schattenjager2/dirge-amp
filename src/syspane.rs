//! The sys-info pane (`I`): the machine under the deck, as a plain
//! console list, most important first. Every figure is read from the OS,
//! the drivers or the audio stream, or measured here; where none is to be
//! had the line says "—" rather than guess. See sysinfo.rs for the
//! sources.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{StatsWindow, Track};
use crate::render::FrameTiming;
use crate::sysinfo::{self, grouped, mb, middle, mib, tilde};
use crate::App;

/// How often the pane's figures are read (s): often enough to watch,
/// slowly enough to read.
pub const REFRESH_S: f32 = 0.5;
/// The window frame times are summed over (s).
const FRAME_WINDOW_S: f32 = 2.0;
/// The longest a path is shown (characters, shortened in the middle).
const PATH_CHARS: usize = 76;

/// One frame, as measured: when, its interval (ms, unclamped), the
/// analysis's CPU time (ms) and the renderer's timing.
#[derive(Clone, Copy)]
pub struct FrameSample {
    pub at: Instant,
    pub dt_ms: f32,
    pub analysis_ms: f32,
    pub timing: FrameTiming,
}

/// The frames of the last FRAME_WINDOW_S, always kept (it's cheap), so the
/// pane has them the moment it opens.
#[derive(Default)]
pub struct FrameRing(VecDeque<FrameSample>);

impl FrameRing {
    pub fn push(&mut self, s: FrameSample) {
        self.0.push_back(s);
        while self.0.front().is_some_and(|f| s.at.duration_since(f.at).as_secs_f32() > FRAME_WINDOW_S) {
            self.0.pop_front();
        }
    }
}

/// The open pane: its rows, when they were read, and the readings the
/// rates are taken between.
pub struct SysPane {
    at: Instant,
    rows: Vec<(String, String)>,
    cpu: (Instant, Duration),
    gpu_busy: Option<(Instant, Vec<(String, u64)>)>,
    audio: Option<StatsWindow>,
    /// Facts that don't change while running.
    cpu_model: Option<(String, usize)>,
    kernel: Option<String>,
}

impl SysPane {
    pub fn open(app: &App) -> Self {
        // The audio figures cover the time since the last reading: start
        // a fresh window now.
        if let Some(p) = &app.player {
            p.stats();
        }
        let now = Instant::now();
        Self {
            at: now,
            rows: Vec::new(),
            cpu: (now, sysinfo::cpu_time()),
            gpu_busy: sysinfo::gpu_use().map(|g| (now, g.engines)),
            audio: None,
            cpu_model: sysinfo::cpu_model(),
            kernel: sysinfo::kernel(),
        }
    }
}

const DASH: &str = "\u{2014}";

fn ms(s: f64) -> String {
    format!("{:.1} ms", s * 1000.0)
}

fn pct(x: f64) -> String {
    if x < 0.1 { format!("{:.2}%", x) } else { format!("{:.1}%", x) }
}

fn hms(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// A track's decoded audio in memory (bytes, by allocation).
fn track_bytes(t: &Track) -> u64 {
    (t.samples.capacity() * std::mem::size_of::<f32>()) as u64
}

impl App {
    /// The pane's rows, read afresh every REFRESH_S while it's open.
    pub(crate) fn sys_rows(&mut self) -> Vec<(String, String)> {
        let now = Instant::now();
        let Some(pane) = &self.sys else { return Vec::new() };
        if !pane.rows.is_empty() && now.duration_since(pane.at).as_secs_f32() < REFRESH_S {
            return pane.rows.clone();
        }
        let rows = self.read_sys(now);
        if let Some(p) = &mut self.sys {
            p.rows = rows.clone();
            p.at = now;
        }
        rows
    }

    fn read_sys(&mut self, now: Instant) -> Vec<(String, String)> {
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut row = |k: &str, v: String| rows.push((k.to_string(), v));
        let first = self.sys.as_ref().is_some_and(|p| p.rows.is_empty());

        // Rates between this reading and the last.
        let cpu_now = sysinfo::cpu_time();
        let gpu = sysinfo::gpu_use();
        let audio = self.player.as_ref().map(|p| p.stats());
        let pane = self.sys.as_mut().expect("pane open");
        let wall = now.duration_since(pane.cpu.0).as_secs_f64();
        let cpu_share = (!first && wall > 0.05).then(|| (cpu_now - pane.cpu.1).as_secs_f64() / wall * 100.0);
        pane.cpu = (now, cpu_now);
        // Each engine's share of the time since the last reading (the
        // ones that did anything).
        let gpu_busy: Option<Vec<(String, f64)>> = match (&gpu, &pane.gpu_busy) {
            (Some(g), Some((t, before))) if !first => {
                let wall = now.duration_since(*t).as_secs_f64();
                (wall > 0.05).then(|| {
                    g.engines
                        .iter()
                        .filter_map(|(e, ns)| {
                            let was = before.iter().find(|(k, _)| k == e).map_or(0, |b| b.1);
                            let d = ns.saturating_sub(was);
                            (d > 0).then(|| (e.clone(), d as f64 / 1e9 / wall * 100.0))
                        })
                        .collect()
                })
            }
            _ => None,
        };
        pane.gpu_busy = gpu.as_ref().map(|g| (now, g.engines.clone()));
        // An audio window with no callbacks in it (a stream just opened)
        // keeps the last one's figures.
        if let Some(a) = audio.filter(|a| a.frames.is_some()) {
            pane.audio = Some(a);
        } else if self.player.is_none() {
            pane.audio = None;
        }
        let audio = pane.audio;
        let (cpu_model, kernel) = (pane.cpu_model.clone(), pane.kernel.clone());

        row("SYS-INFO", "I closes \u{00b7} i: the controls \u{00b7} read twice a second".into());

        // MEMORY
        row("MEMORY", String::new());
        let mem = sysinfo::proc_mem();
        match mem {
            Some(m) => {
                row("process", format!("{} resident \u{00b7} peak {}", mib(m.rss), mib(m.peak)));
                let mut kinds = format!("heap & buffers {} \u{00b7} program & libraries {} \u{00b7} shared {}", mib(m.anon), mib(m.file), mib(m.shmem));
                if m.swap > 0 {
                    kinds += &format!(" \u{00b7} swapped out {}", mib(m.swap));
                }
                row("", kinds);
            }
            None => row("process", DASH.into()),
        }
        // The decoded tracks, each counted once (one track can have two
        // roles, e.g. playing and kept for the handover).
        let mut seen: Vec<*const Track> = Vec::new();
        let mut parts = Vec::new();
        let mut total = 0;
        let playing = self.player.as_ref().map(|p| p.track.clone()).or_else(|| self.cur_track.clone());
        let held: [(&str, Option<Arc<Track>>); 7] = [
            ("playing", playing),
            ("loading", self.loading.as_ref().and_then(|p| p.track.clone())),
            ("dropping", self.dropping.as_ref().and_then(|p| p.track.clone())),
            ("ahead", self.next.as_ref().and_then(|p| p.track.clone())),
            ("behind", self.behind.as_ref().and_then(|p| p.track.clone())),
            ("kept", self.prev.as_ref().and_then(|p| p.track.clone())),
            ("spare", self.spare.as_ref().and_then(|p| p.track.clone())),
        ];
        for (role, t) in held {
            let Some(t) = t else { continue };
            if seen.contains(&Arc::as_ptr(&t)) {
                continue;
            }
            seen.push(Arc::as_ptr(&t));
            let b = track_bytes(&t);
            total += b;
            parts.push(format!("{role} {}", mib(b)));
        }
        if parts.is_empty() {
            row("decoded", "no tracks held".into());
        } else {
            row("decoded", format!("{} track{} \u{00b7} {}", parts.len(), if parts.len() == 1 { "" } else { "s" }, mib(total)));
            row("", parts.join(" \u{00b7} "));
        }
        // The analyses (loudness, envelope, bands, histograms), each once.
        let mut louds: Vec<Arc<crate::meters::FileLoudness>> = Vec::new();
        let preps = [&self.loading, &self.dropping, &self.next, &self.behind, &self.prev, &self.spare];
        louds.extend(self.loudness.clone());
        louds.extend(preps.iter().filter_map(|p| p.as_ref().and_then(|p| p.loud.clone())));
        if let Some(s) = &self.survey {
            louds.extend(s.analyses());
        }
        let mut lseen: Vec<*const crate::meters::FileLoudness> = Vec::new();
        let mut lbytes = 0;
        for l in &louds {
            if !lseen.contains(&Arc::as_ptr(l)) {
                lseen.push(Arc::as_ptr(l));
                lbytes += l.heap_bytes();
            }
        }
        if !lseen.is_empty() {
            row("analysis", format!("{} \u{00b7} {} track{} (loudness, envelope, bands, histograms)", mib(lbytes), lseen.len(), if lseen.len() == 1 { "" } else { "s" }));
        }
        let mut arts: Vec<Arc<crate::art::Art>> = Vec::new();
        arts.extend(self.art.clone().flatten());
        arts.extend(preps.iter().filter_map(|p| p.as_ref().and_then(|p| p.art.clone().flatten())));
        let mut aseen: Vec<*const crate::art::Art> = Vec::new();
        let mut abytes = 0;
        for a in &arts {
            if !aseen.contains(&Arc::as_ptr(a)) {
                aseen.push(Arc::as_ptr(a));
                abytes += a.heap_bytes();
            }
        }
        if !aseen.is_empty() {
            row("art", format!("{} \u{00b7} {} cover{} decoded for the pane", mib(abytes), aseen.len(), if aseen.len() == 1 { "" } else { "s" }));
        }
        if let Some(s) = &self.survey {
            let (ready, failed, n, _) = s.progress();
            let mut v = format!("{ready} / {n} tracks measured");
            if failed > 0 {
                v += &format!(" \u{00b7} {failed} wouldn't decode");
            }
            let w = s.working();
            if w > 0 {
                v += &format!(" \u{00b7} {w} decoding now (held while measured)");
            }
            row("survey", v);
        }
        match &gpu {
            Some(g) if !g.memory.is_empty() => {
                let regions: Vec<String> = g.memory.iter().map(|(r, b)| format!("{r} {}", mib(*b))).collect();
                row("gpu", format!("{} \u{00b7} the {} driver's count", regions.join(" \u{00b7} "), g.driver));
            }
            _ => row("gpu", DASH.into()),
        }
        let threads = mem.map_or(DASH.to_string(), |m| m.threads.to_string());
        row("cpu", format!("{} of one core \u{00b7} {threads} threads in the app", cpu_share.map_or("\u{2026}".into(), pct)));
        match sysinfo::meminfo() {
            Some((avail, total)) => row("system", format!("{} available of {}", mib(avail), mib(total))),
            None => row("system", DASH.into()),
        }

        // TRACK
        row("TRACK", String::new());
        let entry = self.tape.get(self.tape_pos);
        match (&self.player, entry) {
            (Some(p), Some(e)) => {
                let t = &p.track;
                let i = &t.info;
                row("file", middle(&tilde(&e.path), PATH_CHARS));
                let disk = std::fs::metadata(&e.path).ok().map(|m| m.len());
                match disk {
                    Some(d) => {
                        let mut v = format!("{} bytes ({})", grouped(d), mb(d));
                        if i.audio_bytes > 0 && i.audio_bytes <= d {
                            v += &format!(" \u{00b7} audio {} \u{00b7} container & tags {}", mb(i.audio_bytes), mb(d - i.audio_bytes));
                        }
                        row("on disk", v);
                    }
                    None => row("on disk", DASH.into()),
                }
                let cover = match &self.art {
                    None => "looking\u{2026}".to_string(),
                    Some(None) => "none".into(),
                    Some(Some(a)) => format!("{} \u{00d7} {} {} \u{00b7} {} \u{00b7} {}", a.width, a.height, a.format, mb(a.file_bytes as u64), a.source),
                };
                row("cover", cover);
                let frames = t.frames() as u64;
                row("decoded", format!("{} \u{00b7} {} frames \u{00d7} 2 ch \u{00d7} 32-bit float", mib(track_bytes(t)), grouped(frames)));
                // (The codec's own name only where it says more than the
                // container's.)
                let codec = (!i.codec.eq_ignore_ascii_case(&i.container)).then(|| i.codec.clone());
                let mut fmt: Vec<String> = [Some(i.container.clone()), codec].into_iter().flatten().collect();
                fmt.extend([i.encoding(), format!("{} Hz", t.sample_rate), i.channel_name().to_lowercase(), hms(t.duration_secs())]);
                row("format", fmt.join(" \u{00b7} "));
                if let Some(e) = &i.encoder {
                    row("encoder", format!("{} (the file's info tag)", e.text()));
                }
                // What a lossless file's packing makes of its PCM: the
                // audio's bytes against the samples it holds at its own
                // depth and channel count.
                if let (Some(bits), true) = (i.bits, i.audio_bytes > 0 && i.channels > 0) {
                    let pcm = frames * i.channels as u64 * bits as u64 / 8;
                    if pcm > 0 {
                        row("packing", format!("audio is {:.1}% of the {bits}-bit PCM it holds ({})", i.audio_bytes as f64 / pcm as f64 * 100.0, mb(pcm)));
                    }
                }
                let secs: Option<f64> = self.tape.iter().map(|e| e.secs).sum();
                let bytes: Option<u64> = self.tape.iter().map(|e| e.bytes).sum();
                row(
                    "tape",
                    format!(
                        "track {} / {} \u{00b7} {} \u{00b7} {} on disk",
                        self.tape_pos + 1,
                        self.tape.len(),
                        secs.map_or(DASH.into(), hms),
                        bytes.map_or(DASH.into(), mb)
                    ),
                );
            }
            _ => row("", if self.loading.is_some() || self.tape_rx.is_some() { "loading\u{2026}".into() } else { "no tape".into() }),
        }

        // AUDIO
        row("AUDIO", String::new());
        let hw = sysinfo::hw_outputs();
        let pw = sysinfo::pipewire_running();
        match &self.player {
            Some(p) => {
                let mut s = format!("{} Hz \u{00b7} {} ch \u{00b7} 32-bit float", p.device_rate, p.channels);
                if p.resampled {
                    s += &format!(" \u{00b7} resampled from the file's {} Hz", p.track.sample_rate);
                }
                row("stream", s);
                row(
                    "buffer",
                    match p.buffer {
                        Some(n) => format!("{n} frames ({}) asked and granted", ms(n as f64 / p.device_rate as f64)),
                        None => "the device's own (it refused a small fixed one)".into(),
                    },
                );
                match audio {
                    Some(a) => {
                        if let Some((lo, hi)) = a.frames {
                            let each = if lo == hi { format!("{lo}") } else { format!("{lo}\u{2013}{hi}") };
                            row("callbacks", format!("{each} frames each \u{00b7} {} so far", grouped(a.callbacks)));
                        }
                        if !a.reports_delay {
                            row("delay", "not reported to the app on this path (ALSA's delay reads 0)".into());
                        } else if let Some((lo, hi)) = a.delay_ms {
                            row("delay", format!("{lo:.1}\u{2013}{hi:.1} ms ahead of the speaker, as ALSA reports to the app"));
                        }
                        if let Some((avg, peak)) = a.load {
                            row("load", format!("{} of real time \u{00b7} worst callback {}", pct(avg * 100.0), pct(peak * 100.0)));
                        }
                        // (Seen only where ALSA reports the delay: an empty
                        // buffer is a callback finding none left.)
                        if a.reports_delay {
                            row("ran dry", format!("{} callback{} found the buffer empty since the stream opened", a.empty, if a.empty == 1 { "" } else { "s" }));
                        }
                    }
                    None => row("callbacks", "\u{2026}".into()),
                }
                // The way out: the app's ALSA device, the sound server
                // where one holds the card, the card.
                let mut path = vec![format!("ALSA \"{}\"", p.device_name)];
                let owners: Vec<&sysinfo::HwOut> = hw.iter().collect();
                let server = owners.iter().find_map(|h| h.owner.clone().filter(|o| o != env!("CARGO_BIN_NAME")));
                match server {
                    Some(o) => path.push(o),
                    None if pw => path.push("pipewire".into()),
                    None => {}
                }
                if let [h] = owners.as_slice() {
                    path.push(format!("{} (card {})", h.name, h.card));
                }
                row("path", path.join(" \u{2192} "));
                let mut amp = vec![format!("gain {:+.1} dB", self.gain_db)];
                amp.push(if self.mono { "mono".into() } else { "stereo".into() });
                amp.push(format!("speed {:.3}x", self.varispeed()));
                row("amp", amp.join(" \u{00b7} "));
            }
            None => row("stream", "none open (no tape)".into()),
        }
        if hw.is_empty() {
            row("hardware", "no playback stream running on any card".into());
        }
        for h in &hw {
            let who = match (&h.owner, h.owner_pid) {
                (Some(o), Some(pid)) => format!(" \u{00b7} held by {o} (pid {pid})"),
                _ => String::new(),
            };
            row("hardware", format!("card {} {} \u{00b7} {} \u{00b7} {} Hz \u{00b7} {} ch{who}", h.card, h.name, h.format, h.rate, h.channels));
            let r = h.rate.max(1) as f64;
            let mut v = format!("period {} \u{00b7} buffer {} frames ({})", grouped(h.period), grouped(h.buffer), ms(h.buffer as f64 / r));
            if let Some(d) = h.delay {
                v += &format!(" \u{00b7} {} queued at the card now ({})", grouped(d.max(0) as u64), ms(d as f64 / r));
            }
            row("", v);
        }

        // VIDEO
        row("VIDEO", String::new());
        let f = &self.frames.0;
        if f.len() >= 2 {
            let n = f.len() as f32;
            let span = f.back().unwrap().at.duration_since(f.front().unwrap().at).as_secs_f32();
            let avg = f.iter().map(|s| s.dt_ms).sum::<f32>() / n;
            let worst = f.iter().map(|s| s.dt_ms).fold(0.0, f32::max);
            let fps = if span > 0.0 { (n - 1.0) / span } else { 0.0 };
            row("frames", format!("{avg:.1} ms avg \u{00b7} {worst:.1} ms worst \u{00b7} {fps:.1} fps (last {FRAME_WINDOW_S:.0} s)"));
            let a = f.iter().map(|s| s.analysis_ms).sum::<f32>() / n;
            let e = f.iter().map(|s| s.timing.encode).sum::<f32>() / n;
            let w = f.iter().map(|s| s.timing.acquire + s.timing.present).sum::<f32>() / n;
            row("cpu", format!("analysis {a:.2} ms \u{00b7} drawing {e:.2} ms \u{00b7} waiting on the display {w:.1} ms (a frame, avg)"));
        } else {
            row("frames", "\u{2026}".into());
        }
        let refresh = self.window.as_ref().and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz());
        if let Some(r) = &self.renderer {
            let (fmt, (w, h), mode, (cw, ch), cfmt) = r.surface_info();
            let pacing = match mode {
                wgpu::PresentMode::Fifo => "FIFO: each frame waits for the refresh (vsync)".to_string(),
                m => format!("{m:?}"),
            };
            row("display", format!("{} \u{00b7} {pacing}", refresh.map_or(DASH.into(), |r| format!("{:.2} Hz", r as f64 / 1000.0))));
            let g = &r.gpu;
            row("gpu", format!("{} \u{00b7} {:?} \u{00b7} {:?}", g.name, g.device_type, g.backend));
            let driver = [g.driver.as_str(), g.driver_info.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
            if !driver.is_empty() {
                row("driver", driver);
            }
            let busy = match (&gpu_busy, &gpu) {
                (Some(b), _) if b.is_empty() => "idle".to_string(),
                (Some(b), _) => {
                    let e: Vec<String> = b.iter().map(|(e, p)| format!("{e} {}", pct(*p))).collect();
                    format!("{} of the time (the driver's count, per engine)", e.join(" \u{00b7} "))
                }
                (None, Some(_)) => "\u{2026}".into(),
                (None, None) => DASH.into(),
            };
            row("busy", busy);
            let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
            row("surface", format!("{w} \u{00d7} {h} px \u{00b7} scale {scale} \u{00b7} {fmt:?}"));
            row("canvas", format!("{cw} \u{00d7} {ch} px \u{00b7} {cfmt:?}, drawn at this size and filtered to the window"));
        }

        // SYSTEM
        row("SYSTEM", String::new());
        let commit = env!("DIRGE_COMMIT");
        let mut build = vec![format!("dirge-amp {}", env!("CARGO_PKG_VERSION"))];
        if !commit.is_empty() {
            build.push(commit.to_string());
        }
        build.push(if cfg!(debug_assertions) { "debug".into() } else { "release".into() });
        if !env!("DIRGE_RUSTC").is_empty() {
            build.push(env!("DIRGE_RUSTC").into());
        }
        row("build", build.join(" \u{00b7} "));
        let display = self.window.as_ref().and_then(|w| {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            Some(match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_) => "X11",
                RawWindowHandle::Wayland(_) => "Wayland",
                _ => return None,
            })
        });
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok().filter(|d| !d.is_empty());
        let os: Vec<String> = [kernel, display.map(String::from), desktop].into_iter().flatten().collect();
        row("os", if os.is_empty() { DASH.into() } else { os.join(" \u{00b7} ") });
        row("cpu", cpu_model.map_or(DASH.into(), |(m, n)| format!("{m} \u{00b7} {n} logical CPUs")));
        row("settings", crate::settings::file().map_or("not kept (DIRGE_NO_SETTINGS)".into(), |p| tilde(&p)));
        row("shortlist", tilde(self.shortlist.file()));
        row("uptime", hms(now.duration_since(self.started).as_secs_f64()));
        rows
    }
}

//! The machine under the deck, for the sys-info pane (`I`): what the OS,
//! the drivers and the sound system say about this process, read straight
//! from where they publish it. Nothing here estimates: a figure the system
//! doesn't give is left out (the pane shows "—").
//!
//! Sources (Linux):
//! - /proc/self/status: resident memory and its kinds, peak, swap, threads
//! - getrusage: CPU time used (user + system)
//! - /proc/meminfo: the machine's available and total memory
//! - /proc/self/fdinfo: the GPU driver's own count of this process's
//!   graphics memory and GPU busy time (the DRM "fdinfo" interface)
//! - /proc/asound: the sound cards, and each running playback stream's
//!   hardware parameters, delay and owner
//! - uname, /proc/cpuinfo: kernel and processor

use std::path::Path;
use std::time::Duration;

/// Memory as /proc/self/status reports it (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcMem {
    /// Resident set: in RAM now.
    pub rss: u64,
    /// Peak resident set ("high water mark").
    pub peak: u64,
    /// Of the resident set: anonymous (heap, buffers), file-backed (the
    /// program, its libraries, mapped files) and shared memory.
    pub anon: u64,
    pub file: u64,
    pub shmem: u64,
    pub swap: u64,
    pub threads: u64,
}

/// A `Key:   1234 kB` field, in bytes.
fn kb_field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let v = l.strip_prefix(key)?.strip_prefix(':')?.trim();
        let n: u64 = v.split_whitespace().next()?.parse().ok()?;
        Some(if v.ends_with("kB") || v.ends_with("KiB") { n * 1024 } else { n })
    })
}

pub fn parse_status(text: &str) -> ProcMem {
    let f = |k| kb_field(text, k).unwrap_or(0);
    ProcMem {
        rss: f("VmRSS"),
        peak: f("VmHWM"),
        anon: f("RssAnon"),
        file: f("RssFile"),
        shmem: f("RssShmem"),
        swap: f("VmSwap"),
        threads: f("Threads"),
    }
}

pub fn proc_mem() -> Option<ProcMem> {
    std::fs::read_to_string("/proc/self/status").ok().map(|t| parse_status(&t))
}

/// The machine's memory: (available, total) bytes.
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    Some((kb_field(text, "MemAvailable")?, kb_field(text, "MemTotal")?))
}

pub fn meminfo() -> Option<(u64, u64)> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// CPU time this process has used, user and system together.
pub fn cpu_time() -> Duration {
    // SAFETY: getrusage only writes the struct it's handed.
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        ru
    };
    let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

/// The GPU driver's account of this process (DRM fdinfo), summed over
/// its clients (each client counted once, however many descriptors).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuUse {
    pub driver: String,
    /// Memory by region (bytes), in the driver's names ("vram", "gtt", ...),
    /// the regions holding anything.
    pub memory: Vec<(String, u64)>,
    /// Each engine's busy time so far (ns), in the driver's names ("gfx",
    /// "compute", ...): engines run side by side, so they're kept apart.
    pub engines: Vec<(String, u64)>,
}

/// One fdinfo file's (driver, client id, memory regions, engine ns), if
/// it's a DRM client's.
fn parse_fdinfo(text: &str) -> Option<(String, String, Vec<(String, u64)>, Vec<(String, u64)>)> {
    let field = |k: &str| text.lines().find_map(|l| Some(l.strip_prefix(k)?.strip_prefix(':')?.trim().to_string()));
    let driver = field("drm-driver")?;
    let client = field("drm-client-id").unwrap_or_default();
    let mut memory = Vec::new();
    // drm-total-<region> is the standard key; older drivers only give
    // drm-memory-<region>.
    let total: Vec<_> = text.lines().filter(|l| l.starts_with("drm-total-")).collect();
    let keys = if total.is_empty() { "drm-memory-" } else { "drm-total-" };
    for l in text.lines() {
        let Some(rest) = l.strip_prefix(keys) else { continue };
        let Some((region, v)) = rest.split_once(':') else { continue };
        let v = v.trim();
        let Some(n) = v.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()) else { continue };
        let unit = match v.split_whitespace().nth(1) {
            Some("KiB") => 1024,
            Some("MiB") => 1024 * 1024,
            Some("GiB") => 1024 * 1024 * 1024,
            _ => 1,
        };
        if n > 0 {
            memory.push((region.trim().to_string(), n * unit));
        }
    }
    let engines = text
        .lines()
        .filter_map(|l| l.strip_prefix("drm-engine-"))
        .filter(|r| !r.starts_with("capacity"))
        .filter_map(|r| {
            let (name, v) = r.split_once(':')?;
            Some((name.trim().to_string(), v.split_whitespace().next()?.parse::<u64>().ok()?))
        })
        .collect();
    Some((driver, client, memory, engines))
}

pub fn gpu_use() -> Option<GpuUse> {
    let mut out: Option<GpuUse> = None;
    let mut seen = Vec::new();
    for e in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let Some((driver, client, memory, engines)) = parse_fdinfo(&text) else { continue };
        if seen.contains(&(driver.clone(), client.clone())) {
            continue;
        }
        seen.push((driver.clone(), client));
        let g = out.get_or_insert_with(|| GpuUse { driver, ..Default::default() });
        for (list, add) in [(&mut g.memory, memory), (&mut g.engines, engines)] {
            for (r, n) in add {
                match list.iter_mut().find(|(k, _)| *k == r) {
                    Some(m) => m.1 += n,
                    None => list.push((r, n)),
                }
            }
        }
    }
    out
}

/// A running hardware playback stream, as the kernel's sound driver
/// reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HwOut {
    pub card: u32,
    /// The card's short id and full name ("Alpha", "Lexicon Alpha").
    pub id: String,
    pub name: String,
    pub device: String,
    pub format: String,
    pub rate: u32,
    pub channels: u32,
    pub period: u64,
    pub buffer: u64,
    /// Frames queued ahead of the converter right now.
    pub delay: Option<i64>,
    /// The process that has the device open, and its name.
    pub owner_pid: Option<u32>,
    pub owner: Option<String>,
}

/// /proc/asound/cards: card number → (id, full name).
pub fn parse_cards(text: &str) -> Vec<(u32, String, String)> {
    let mut out = Vec::new();
    for l in text.lines() {
        // " 2 [Alpha          ]: USB-Audio - Lexicon Alpha"
        let t = l.trim_start();
        let Some((num, rest)) = t.split_once(' ') else { continue };
        let Ok(n) = num.parse::<u32>() else { continue };
        let Some(rest) = rest.trim_start().strip_prefix('[') else { continue };
        let Some((id, rest)) = rest.split_once(']') else { continue };
        let name = rest.trim_start_matches(':').split_once(" - ").map_or(rest.trim(), |(_, n)| n).trim();
        out.push((n, id.trim().to_string(), name.to_string()));
    }
    out
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix(':').map(str::trim))
}

/// One substream's hw_params and status, if it's running.
pub fn parse_stream(params: &str, status: &str) -> Option<HwOut> {
    if field(status, "state")? != "RUNNING" {
        return None;
    }
    fn num<T: std::str::FromStr>(t: &str, k: &str) -> Option<T> {
        field(t, k)?.split_whitespace().next()?.parse().ok()
    }
    Some(HwOut {
        format: field(params, "format")?.to_string(),
        rate: num(params, "rate")?,
        channels: num(params, "channels").unwrap_or(0),
        period: num(params, "period_size").unwrap_or(0),
        buffer: num(params, "buffer_size").unwrap_or(0),
        delay: num(status, "delay"),
        owner_pid: num(status, "owner_pid"),
        ..Default::default()
    })
}

/// Every running playback stream on the machine's sound cards.
pub fn hw_outputs() -> Vec<HwOut> {
    let cards = std::fs::read_to_string("/proc/asound/cards").map(|t| parse_cards(&t)).unwrap_or_default();
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc/asound") else { return out };
    for card in dir.flatten() {
        let cn = card.file_name().to_string_lossy().into_owned();
        let Some(n) = cn.strip_prefix("card").and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(pcms) = std::fs::read_dir(card.path()) else { continue };
        for pcm in pcms.flatten() {
            let pn = pcm.file_name().to_string_lossy().into_owned();
            if !(pn.starts_with("pcm") && pn.ends_with('p')) {
                continue;
            }
            let Ok(subs) = std::fs::read_dir(pcm.path()) else { continue };
            for sub in subs.flatten() {
                let read = |f: &str| std::fs::read_to_string(sub.path().join(f)).unwrap_or_default();
                let Some(mut s) = parse_stream(&read("hw_params"), &read("status")) else { continue };
                s.card = n;
                s.device = pn.trim_start_matches("pcm").trim_end_matches('p').to_string();
                if let Some((_, id, name)) = cards.iter().find(|c| c.0 == n) {
                    (s.id, s.name) = (id.clone(), name.clone());
                }
                s.owner = s
                    .owner_pid
                    .and_then(|p| std::fs::read_to_string(format!("/proc/{p}/comm")).ok())
                    .map(|c| c.trim().to_string());
                out.push(s);
            }
        }
    }
    out.sort_by_key(|s| (s.card, s.device.clone()));
    out
}

/// Whether a PipeWire server is running for this user (its socket).
pub fn pipewire_running() -> bool {
    let dir = std::env::var_os("PIPEWIRE_RUNTIME_DIR").or_else(|| std::env::var_os("XDG_RUNTIME_DIR"));
    dir.is_some_and(|d| Path::new(&d).join("pipewire-0").exists())
}

/// The kernel: "Linux 7.3.0-11-generic".
pub fn kernel() -> Option<String> {
    // SAFETY: uname only writes the struct it's handed; its fields are
    // NUL-terminated.
    let u = unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut u) != 0 {
            return None;
        }
        u
    };
    let s = |f: &[libc::c_char]| {
        let b: Vec<u8> = f.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        String::from_utf8_lossy(&b).into_owned()
    };
    Some(format!("{} {}", s(&u.sysname), s(&u.release)))
}

/// The processor's model name and its logical CPU count.
pub fn parse_cpuinfo(text: &str) -> Option<(String, usize)> {
    let model = field(text, "model name")?.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = text.lines().filter(|l| l.starts_with("processor")).count();
    Some((model, n))
}

pub fn cpu_model() -> Option<(String, usize)> {
    parse_cpuinfo(&std::fs::read_to_string("/proc/cpuinfo").ok()?)
}

/// `p` with the home folder written as ~ (so a capture never shows the
/// user's name).
pub fn tilde(p: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        if let Ok(rest) = p.strip_prefix(&home) {
            return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
        }
    }
    p.display().to_string()
}

/// Memory in binary units, as memory is counted: "112.4 MiB".
pub fn mib(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GiB", b / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MiB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KiB", b / 1024.0)
    }
}

/// File sizes in decimal units, as storage is sold and file managers
/// mostly show: "12.0 MB".
pub fn mb(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e4 {
        format!("{:.0} kB", b / 1e3)
    } else {
        format!("{b:.0} bytes")
    }
}

/// 13820312 → "13,820,312".
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Shorten from the middle to `max` characters ("~/Music/…/01 Song.flac").
pub fn middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max < 5 {
        return s.to_string();
    }
    let keep = max - 1;
    let head = keep / 3;
    let tail = keep - head;
    let c: Vec<char> = s.chars().collect();
    c[..head].iter().chain(['\u{2026}'].iter()).chain(c[n - tail..].iter()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status() {
        let t = "Name:\tdirge-amp\nVmHWM:\t   99440 kB\nVmRSS:\t   95076 kB\nRssAnon:\t   19856 kB\nRssFile:\t   75208 kB\nRssShmem:\t      12 kB\nVmSwap:\t       0 kB\nThreads:\t12\n";
        let m = parse_status(t);
        assert_eq!(m.rss, 95076 * 1024);
        assert_eq!(m.peak, 99440 * 1024);
        assert_eq!(m.anon + m.file + m.shmem, m.rss);
        assert_eq!(m.threads, 12);
    }

    #[test]
    fn meminfo_fields() {
        let t = "MemTotal:       15991232 kB\nMemFree:         1234 kB\nMemAvailable:    6123456 kB\n";
        assert_eq!(parse_meminfo(t), Some((6123456 * 1024, 15991232 * 1024)));
    }

    #[test]
    fn fdinfo_amdgpu() {
        let t = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t4319\ndrm-total-cpu:\t0\ndrm-total-gtt:\t150268 KiB\ndrm-total-vram:\t214328 KiB\ndrm-memory-vram:\t214328 KiB\ndrm-engine-gfx:\t1829930248 ns\ndrm-engine-compute:\t1000 ns\n";
        let (d, c, m, engines) = parse_fdinfo(t).unwrap();
        assert_eq!((d.as_str(), c.as_str()), ("amdgpu", "4319"));
        // drm-total-* only (not counted twice with drm-memory-*), empty
        // regions left out.
        assert_eq!(m, vec![("gtt".to_string(), 150268 * 1024), ("vram".to_string(), 214328 * 1024)]);
        assert_eq!(engines, vec![("gfx".to_string(), 1829930248), ("compute".to_string(), 1000)]);
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\n"), None);
        // An older driver: drm-memory-* only.
        let (_, _, m, _) = parse_fdinfo("drm-driver:\ti915\ndrm-memory-system:\t2048 KiB\n").unwrap();
        assert_eq!(m, vec![("system".to_string(), 2048 * 1024)]);
    }

    #[test]
    fn asound() {
        let cards = " 0 [Generic        ]: HDA-Intel - HD-Audio Generic\n                      HD-Audio Generic at 0xdc5c8000 irq 103\n 2 [Alpha          ]: USB-Audio - Lexicon Alpha\n                      Lexicon Lexicon Alpha at usb-0000:c4:00.3-1.1, full speed\n";
        assert_eq!(
            parse_cards(cards),
            vec![(0, "Generic".into(), "HD-Audio Generic".into()), (2, "Alpha".into(), "Lexicon Alpha".into())]
        );
        let params = "access: MMAP_INTERLEAVED\nformat: S24_3LE\nsubformat: STD\nchannels: 2\nrate: 44100 (44100/1)\nperiod_size: 512\nbuffer_size: 32768\n";
        let status = "state: RUNNING\nowner_pid   : 2050\ntrigger_time: 281577.4\ndelay       : 2602\navail       : 30872\n";
        let s = parse_stream(params, status).unwrap();
        assert_eq!((s.format.as_str(), s.rate, s.channels, s.period, s.buffer), ("S24_3LE", 44100, 2, 512, 32768));
        assert_eq!((s.delay, s.owner_pid), (Some(2602), Some(2050)));
        assert_eq!(parse_stream("closed\n", "closed\n"), None);
        assert_eq!(parse_stream(params, "state: PREPARED\n"), None);
    }

    #[test]
    fn cpuinfo() {
        let t = "processor\t: 0\nmodel name\t: AMD Ryzen 7  8845HS w/ Radeon 780M Graphics\nprocessor\t: 1\nmodel name\t: AMD Ryzen 7  8845HS w/ Radeon 780M Graphics\n";
        assert_eq!(parse_cpuinfo(t), Some(("AMD Ryzen 7 8845HS w/ Radeon 780M Graphics".into(), 2)));
    }

    #[test]
    fn formatting() {
        assert_eq!(grouped(13820312), "13,820,312");
        assert_eq!(grouped(512), "512");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(mib(95076 * 1024), "92.8 MiB");
        assert_eq!(mb(12_034_567), "12.0 MB");
        assert_eq!(mb(37_547), "38 kB");
        assert_eq!(mb(892), "892 bytes");
        assert_eq!(middle("abcdefghij", 7), "ab\u{2026}ghij");
        assert_eq!(middle("short", 10), "short");
    }
}

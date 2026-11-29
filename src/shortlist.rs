//! Shortlist: tracks kept while listening, saved as an M3U8 playlist that
//! Mixxx, VLC and foobar2000 import directly.
//!
//! One file per listening session, named by the date the app started
//! (~/Music/Shortlists/2026-11-28.m3u8), so a session that runs past
//! midnight stays in one list. Each keep or un-keep rewrites the file at
//! once (via a temporary file and a rename), so nothing is lost if the app
//! closes. Keeping a track that's already on the list does nothing.

use std::path::{Path, PathBuf};

struct Entry {
    path: PathBuf,
    /// The #EXTINF line's length (s) and "Artist - Title".
    secs: i64,
    label: String,
}

pub struct Shortlist {
    file: PathBuf,
    entries: Vec<Entry>,
}

/// Today's local date as YYYY-MM-DD.
fn local_date() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: localtime_r only writes the tm we hand it.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}

/// The shortlist folder: DIRGE_SHORTLIST_DIR, else ~/Music/Shortlists.
fn folder() -> PathBuf {
    if let Some(d) = std::env::var_os("DIRGE_SHORTLIST_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Music").join("Shortlists")
}

impl Shortlist {
    /// This session's list, picking up what an earlier run today kept.
    pub fn open() -> Self {
        let file = folder().join(format!("{}.m3u8", local_date()));
        let entries = std::fs::read_to_string(&file).map(|t| parse(&t)).unwrap_or_default();
        Self { file, entries }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn contains(&self, path: &Path) -> bool {
        let p = absolute(path);
        self.entries.iter().any(|e| e.path == p)
    }

    /// Keep `path`, or un-keep it if it's already on the list. Returns
    /// whether it's kept now.
    pub fn toggle(&mut self, path: &Path, secs: f64, label: &str) -> std::io::Result<bool> {
        let p = absolute(path);
        let kept = if let Some(i) = self.entries.iter().position(|e| e.path == p) {
            self.entries.remove(i);
            false
        } else {
            self.entries.push(Entry { path: p, secs: secs.round() as i64, label: label.to_string() });
            true
        };
        self.save()?;
        Ok(kept)
    }

    fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.file.with_extension("m3u8.tmp");
        std::fs::write(&tmp, render(&self.entries))?;
        std::fs::rename(&tmp, &self.file)
    }
}

fn absolute(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn render(entries: &[Entry]) -> String {
    let mut s = String::from("#EXTM3U\n");
    for e in entries {
        // Commas are fine in the label (it's everything after the first);
        // newlines would end the line.
        let label: String = e.label.chars().filter(|c| !c.is_control()).collect();
        s += &format!("#EXTINF:{},{}\n{}\n", e.secs, label, e.path.display());
    }
    s
}

fn parse(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut info: Option<(i64, String)> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (secs, label) = rest.split_once(',').unwrap_or((rest, ""));
            info = Some((secs.trim().parse().unwrap_or(-1), label.to_string()));
        } else if !line.is_empty() && !line.starts_with('#') {
            let (secs, label) = info.take().unwrap_or((-1, String::new()));
            out.push(Entry { path: PathBuf::from(line), secs, label });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let entries = vec![
            Entry { path: "/music/a b/01 x.flac".into(), secs: 293, label: "Lone - Life Spark".into() },
            Entry { path: "/music/c.mp3".into(), secs: 61, label: "A, B - Title, with commas".into() },
        ];
        let text = render(&entries);
        assert!(text.starts_with("#EXTM3U\n#EXTINF:293,Lone - Life Spark\n/music/a b/01 x.flac\n"));
        let back = parse(&text);
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].label, "A, B - Title, with commas");
        assert_eq!(back[1].secs, 61);
        assert_eq!(back[0].path, PathBuf::from("/music/a b/01 x.flac"));
    }
}

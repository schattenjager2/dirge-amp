//! Remembers the last-used settings between runs, as a small human-readable
//! `key value` file in ~/.config/dirge-amp/settings.conf. Unknown or invalid
//! lines are ignored, so the file can be hand-edited safely.

use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let dir = base.join("dirge-amp");
    // The settings kept under the deck's old name (dirge-viz) come along,
    // once.
    let old = base.join("dirge-viz");
    if !dir.exists() && old.is_dir() {
        let _ = std::fs::rename(&old, &dir);
    }
    Some(dir.join("settings.conf"))
}

/// Where the settings are kept (None: not kept, DIRGE_NO_SETTINGS).
pub fn file() -> Option<PathBuf> {
    path().filter(|_| enabled())
}

/// DIRGE_NO_SETTINGS=1 neither loads nor saves (clean defaults, for testing).
pub fn enabled() -> bool {
    std::env::var_os("DIRGE_NO_SETTINGS").is_none_or(|v| v == "0")
}

pub fn load() -> Vec<(String, String)> {
    let Some(p) = path().filter(|_| enabled()) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(p) else { return Vec::new() };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(char::is_whitespace))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect()
}

pub fn save(text: &str) {
    if !enabled() {
        return;
    }
    let Some(p) = path() else { return };
    let result = (|| {
        std::fs::create_dir_all(p.parent().unwrap())?;
        let tmp = p.with_extension("conf.tmp");
        std::fs::write(&tmp, format!("# dirge-amp settings (saved automatically)\n{text}"))?;
        std::fs::rename(&tmp, &p)
    })();
    if let Err(e) = result {
        eprintln!("could not save settings to {}: {e}", p.display());
    }
}

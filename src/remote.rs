//! One deck: a second launch (the menu, the file manager's Open With, the
//! command line) hands what it was given to the deck already running and
//! leaves, as a tape put into the one machine on the shelf: the files go
//! in as a drop, and a launch with nothing to play brings the deck forward.
//!
//! The running deck listens on a Unix socket in the session's runtime
//! folder (`$XDG_RUNTIME_DIR/dirge-amp.sock`: private to the user, gone at
//! logout). A launch tries it first: if a deck answers, it writes its paths
//! (absolute, NUL-separated; none for "come forward") and exits. If none
//! answers (no socket, or one left by a deck that crashed), it becomes the
//! deck and listens itself.
//!
//! `DIRGE_SEPARATE=1` opens a deck of its own that neither hands over nor
//! listens (tests, or two decks side by side on purpose); `DIRGE_SOCKET`
//! names another socket.

use std::path::{Path, PathBuf};

/// What a launch does.
pub enum Launch {
    /// A deck took the files (or came forward): this launch is done.
    HandedOver,
    /// This is the deck: listen here for the launches after it.
    Deck(Listener),
    /// A deck of its own, unconnected (separate on purpose, or no socket).
    Alone,
}

/// A message from a later launch: these paths as a drop (none: just come
/// forward).
pub type Open = Vec<PathBuf>;

fn separate() -> bool {
    std::env::var_os("DIRGE_SEPARATE").is_some_and(|v| v != "0")
}

fn socket_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("DIRGE_SOCKET") {
        return Some(PathBuf::from(p));
    }
    // No runtime folder (no login session): no sharing, rather than a
    // socket somewhere others might reach.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?;
    Some(PathBuf::from(dir).join("dirge-amp.sock"))
}

/// The bytes a launch sends: each path, absolute, NUL-terminated.
fn encode(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut out = Vec::new();
    for p in paths {
        out.extend_from_slice(cwd.join(p).as_os_str().as_bytes());
        out.push(0);
    }
    out
}

fn decode(bytes: &[u8]) -> Open {
    use std::os::unix::ffi::OsStrExt;
    bytes.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| PathBuf::from(std::ffi::OsStr::from_bytes(s))).collect()
}

/// Hand `paths` to a running deck, if one answers.
fn hand_over(sock: &Path, paths: &[PathBuf]) -> bool {
    use std::io::Write;
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(sock) else { return false };
    s.write_all(&encode(paths)).is_ok() && s.shutdown(std::net::Shutdown::Write).is_ok()
}

/// Decide what this launch is (see Launch).
pub fn launch(paths: &[PathBuf]) -> Launch {
    if separate() {
        return Launch::Alone;
    }
    let Some(sock) = socket_path() else { return Launch::Alone };
    // Twice: two launches at once can both find no deck, and the one that
    // loses the race to listen hands its files to the one that won.
    for _ in 0..2 {
        if hand_over(&sock, paths) {
            return Launch::HandedOver;
        }
        // Nobody answered: a socket left behind is a dead deck's.
        if std::os::unix::net::UnixStream::connect(&sock).is_err() {
            let _ = std::fs::remove_file(&sock);
        }
        match std::os::unix::net::UnixListener::bind(&sock) {
            Ok(l) => return Launch::Deck(Listener { inner: l, path: sock }),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => {
                eprintln!("{}: {e} (opening a deck of its own)", sock.display());
                return Launch::Alone;
            }
        }
    }
    Launch::Alone
}

/// The running deck's socket: removed when the deck closes.
pub struct Listener {
    inner: std::os::unix::net::UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Take later launches' messages, each handed to `deliver`, on a thread
    /// of their own, for as long as the deck runs.
    pub fn serve(self, deliver: impl Fn(Open) + Send + 'static) -> Served {
        let path = self.path.clone();
        let inner = self.inner;
        std::thread::Builder::new()
            .name("one deck".into())
            .spawn(move || {
                use std::io::Read;
                for conn in inner.incoming() {
                    let Ok(mut c) = conn else { continue };
                    // (A launch says its piece and closes; one that hangs
                    // mustn't hold up the next.)
                    let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    if c.read_to_end(&mut buf).is_ok() {
                        deliver(decode(&buf));
                    }
                }
            })
            .ok();
        Served { path }
    }
}

/// Removes the socket when dropped (the deck closing), so the next launch
/// becomes the deck at once.
pub struct Served {
    path: PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_round_trip_absolute() {
        let paths = vec![PathBuf::from("/music/a b • c/01 x.flac"), PathBuf::from("rel/02.mp3")];
        let back = decode(&encode(&paths));
        assert_eq!(back[0], paths[0]);
        assert!(back[1].is_absolute() && back[1].ends_with("rel/02.mp3"));
        assert!(decode(&encode(&[])).is_empty());
    }

    #[test]
    fn a_second_launch_hands_over() {
        let dir = std::env::temp_dir().join(format!("dirge-remote-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("deck.sock");
        // A dead deck's socket is cleared; the launch becomes the deck.
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        assert!(sock.exists() && !hand_over(&sock, &[]));
        let l = std::os::unix::net::UnixListener::bind({
            let _ = std::fs::remove_file(&sock);
            &sock
        })
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let served = Listener { inner: l, path: sock.clone() }.serve(move |o| tx.send(o).unwrap());
        assert!(hand_over(&sock, &[PathBuf::from("/a.flac"), PathBuf::from("/b c.mp3")]));
        let got = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(got, vec![PathBuf::from("/a.flac"), PathBuf::from("/b c.mp3")]);
        assert!(hand_over(&sock, &[]));
        assert!(rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap().is_empty());
        drop(served);
        assert!(!sock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

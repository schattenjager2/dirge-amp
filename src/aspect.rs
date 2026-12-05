//! The window held at the canvas's shape while it is resized, so the
//! canvas fills it with no bars.
//!
//! winit has no aspect setting, so on X11 this is the ICCCM hint
//! (`WM_NORMAL_HINTS` min/max aspect) set directly; the window manager
//! keeps the frame's shape as an edge is dragged. winit read-modify-writes
//! that property, so the aspect survives its own updates. Elsewhere
//! (Wayland has no such request) nothing happens and the letterbox in
//! the renderer stays the fallback, as it does when maximised or full
//! screen, where window managers ignore the hint.

use winit::window::Window;

/// Ask the window manager to keep `w` at `canvas`'s aspect. Best effort.
pub fn hold(w: &Window, canvas: (u32, u32)) {
    #[cfg(target_os = "linux")]
    if let Err(e) = x11::hold(w, canvas) {
        eprintln!("aspect hint not set: {e}");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (w, canvas);
}

#[cfg(target_os = "linux")]
mod x11 {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;
    use x11rb::connection::Connection;
    use x11rb::properties::{AspectRatio, WmSizeHints};
    use x11rb::protocol::xproto::AtomEnum;

    pub fn hold(w: &Window, (cw, ch): (u32, u32)) -> Result<(), Box<dyn std::error::Error>> {
        let id = match w.window_handle()?.as_raw() {
            RawWindowHandle::Xlib(h) => h.window as u32,
            RawWindowHandle::Xcb(h) => h.window.get(),
            _ => return Ok(()), // not X11 (Wayland): the letterbox stays.
        };
        let (conn, _) = x11rb::connect(None)?;
        let mut hints = WmSizeHints::get(&conn, id, AtomEnum::WM_NORMAL_HINTS)?
            .reply()?
            .unwrap_or_default();
        let g = gcd(cw, ch).max(1);
        let r = AspectRatio::new((cw / g) as i32, (ch / g) as i32);
        hints.aspect = Some((r, r));
        // ICCCM applies the aspect to the size less the base size; the
        // canvas is the whole window, so no base.
        hints.base_size = None;
        hints.set(&conn, id, AtomEnum::WM_NORMAL_HINTS)?.check()?;
        conn.flush()?;
        Ok(())
    }

    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
}

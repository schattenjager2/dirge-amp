//! A DJ controller's platters as a hand on the record. Deliberately quiet:
//! it shows nothing, and only reads a Pioneer DDJ-200 when one is plugged in
//! (watched for, so plugging it in later works too). Either deck's Play
//! plays / pauses; touching either platter's top puts a hand on the record,
//! and turning it moves the record as far as a turntable would; turning it
//! by its edge, untouched, nudges the record ahead or back of the motor, as
//! a push on a turning platter does.
//!
//! The DDJ-200's messages, as measured (aseqdump, 2026-12-08), on MIDI
//! channel 0 (left deck) or 1 (right): Play is note 11; touching the
//! platter's top is note 54 on, letting go note 54 off; turning it while
//! touched is CC 34, relative to 64 (65 a step clockwise, 63 a step back),
//! about every 5.4 ms with the steps since the last. Turned untouched (by
//! its edge, or coasting after a flick) it's CC 33, the same steps. It
//! can't feel a finger dragging on its edge, only turning.
//! ALSA lets other programs (Mixxx) read the same port at the same time.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use midir::{Ignore, MidiInput, MidiInputConnection};

/// Steps of CC 34 per turn of the platter: five separate single turns,
/// measured, came to 404 to 415.
pub const STEPS_PER_TURN: f64 = 410.0;
/// One turn of the platter is one turn of a record at 33 1/3 rpm.
pub const TURN_S: f64 = 60.0 / (100.0 / 3.0);

/// How often (s) to look for the controller coming or going.
const WATCH_S: u64 = 2;
const PORT: &str = "DDJ-200";

pub enum Control {
    Play,
    /// A platter's top touched (true) or let go, by deck.
    Touch(usize, bool),
    /// A touched platter turned, by deck: steps, clockwise positive.
    Turn(usize, i32),
    /// A platter turned untouched (by its edge), either deck: steps.
    Edge(i32),
}

/// Watches for the controller, in its own thread, for as long as the
/// receiver lives.
pub fn watch() -> Receiver<Control> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("platter".into()).spawn(move || run(tx));
    rx
}

fn run(tx: Sender<Control>) {
    let mut conn: Option<MidiInputConnection<()>> = None;
    loop {
        let found = MidiInput::new("dirge-viz").ok().and_then(|m| {
            let port = m.ports().into_iter().find(|p| m.port_name(p).is_ok_and(|n| n.contains(PORT)))?;
            Some((m, port))
        });
        match (found, conn.is_some()) {
            (Some((mut m, port)), false) => {
                m.ignore(Ignore::All);
                let tx = tx.clone();
                match m.connect(&port, "controller", move |_, msg, _| parse(msg, &tx), ()) {
                    Ok(c) => {
                        eprintln!("controller: {PORT} connected");
                        conn = Some(c);
                    }
                    Err(e) => eprintln!("controller: {PORT} found, not connected: {e}"),
                }
            }
            (None, true) => {
                eprintln!("controller: {PORT} gone");
                conn = None;
                // Unplugged mid-scratch: the hands come off.
                for d in 0..2 {
                    if tx.send(Control::Touch(d, false)).is_err() {
                        return;
                    }
                }
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_secs(WATCH_S));
        // (The program has stopped listening: stop watching.)
        if tx.send(Control::Turn(0, 0)).is_err() {
            return;
        }
    }
}

fn parse(msg: &[u8], tx: &Sender<Control>) {
    let [status, a, b] = *msg else { return };
    let deck = (status & 0x0F) as usize;
    if deck > 1 {
        return;
    }
    let ev = match (status & 0xF0, a) {
        (0x90, 11) if b > 0 => Control::Play,
        (0x90, 54) => Control::Touch(deck, b > 0),
        (0x80, 54) => Control::Touch(deck, false),
        (0xB0, 34) => Control::Turn(deck, b as i32 - 64),
        (0xB0, 33) => Control::Edge(b as i32 - 64),
        _ => return,
    };
    let _ = tx.send(ev);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(msg: &[u8]) -> Option<Control> {
        let (tx, rx) = channel();
        parse(msg, &tx);
        rx.try_recv().ok()
    }

    #[test]
    fn reads_the_ddj200() {
        assert!(matches!(one(&[0x90, 11, 127]), Some(Control::Play)));
        assert!(one(&[0x90, 11, 0]).is_none());
        assert!(matches!(one(&[0x91, 54, 127]), Some(Control::Touch(1, true))));
        assert!(matches!(one(&[0x90, 54, 0]), Some(Control::Touch(0, false))));
        assert!(matches!(one(&[0x80, 54, 64]), Some(Control::Touch(0, false))));
        assert!(matches!(one(&[0xB0, 34, 67]), Some(Control::Turn(0, 3))));
        assert!(matches!(one(&[0xB1, 34, 63]), Some(Control::Turn(1, -1))));
        assert!(matches!(one(&[0xB0, 33, 62]), Some(Control::Edge(-2))));
        // Shift + platter, other channels: nothing.
        assert!(one(&[0xB0, 41, 65]).is_none());
        assert!(one(&[0x92, 54, 127]).is_none());
    }
}

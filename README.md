# dirge-amp

A music player for Linux that feels like a tape deck.

![dirge-amp in the Ice theme, with the goniometer and scope](docs/deck-ice.png)

Drop an album folder, a few files or a playlist onto the window and the tracks
are spliced together into one continuous tape. It plays through, gapless, and
stops. Perfect for close listening to whole records while avoiding playlist
anxiety.

Click and drag to grab the timeline and scratch, throw or cue by hand. Hold the
arrow keys to wind through the tape, and it runs seamlessly from one song into
the next. Hold space for a J-card view to select a tune.

During playback you can view a goniometer, scope, spectrum, spectrogram,
loudness meters and more, all drawn straight from the signal, in a variety of
hardware-flavored themes.

Audition tracks for DJ sets and build playlists on the fly by pressing `k` to
keep. BPM is measured automatically and shows up on the file card.

![dirge-amp in the Stereo Pair theme, with the waveform timeline and bars](docs/deck-stereo-pair.png)

## Running it

You'll need Rust, the ALSA headers (`libasound2-dev` on Debian/Ubuntu) and a
GPU with Vulkan or OpenGL.

```
cargo run --release -- path/to/album
```

To add it to your desktop menu:

```
cargo build --release
packaging/install-local.sh
```

`packaging/uninstall-local.sh` takes it back out.

Plays FLAC, WAV, AIFF, ALAC and MP3. On Wayland it runs through XWayland. I've
only used it on Linux.

## Keys

Press `i` in the app for this list with the current settings.

| key | action |
| --- | --- |
| space | play / pause; hold for the track list (↑ ↓ to pick, release to play) |
| left / right | jump 5 s (shift: 30 s); hold to wind (shift: faster, silent) |
| home | back to start |
| delete | eject |
| q / Q | go to the mark / set the mark |
| mouse | on the timeline: drag to scratch, or throw it |
| double-click | on the timeline: play from there |
| wheel | on the timeline: move 1 s per notch |
| right-click | on the timeline: its span (as N) |
| , . < > | speed −/+0.1%, −/+1% (±8% range) |
| / | reverse |
| ; | back to normal speed |
| ' | normal / 45 at 33 / half speed |
| tab | layout: both panels / left / right |
| l | left panel: goniometer / polar / phase portrait / sample histogram / cycle return map / album art |
| w | right panel: spectrum / scope / spectrogram / bars |
| n / N | timeline: dot matrix / waveform / frequency bands / off; N: span 15 s / 30 s / 1 min / 2 min |
| h | theme: Ice / P31 / P7 / Stereo Pair / Sodium / Plotter / Bitmap |
| d | phase portrait delay; histogram window |
| s | histogram scale: linear / log |
| b | scope timebase; spectrogram span; bars: ⅓ octave / octave |
| r | scope trigger: free-run / triggered / triggered on the lows; bars: fast / slow |
| a / A | scope acquisition: sample / average / envelope; A: depth, 4 to 256 sweeps |
| m | scope lanes: left/right or mid/side |
| e | band: full / low / mid / high / stack |
| c | scope CRT phosphor on/off |
| up / down | beam brightness |
| z | zoom 1x / 2x / 4x |
| p | persistence 15 / 35 / 100 / 300 ms |
| t | spectrum tilt 0 / 3 / 4.5 dB/oct |
| o | spectrum smoothing off / 1/24 / 1/12 / 1/6 octave |
| g | grid and labels on/off |
| v | meters on/off |
| j | file card on/off |
| x | metronome on/off |
| k | add / remove the track on today's shortlist (M3U8) |
| u / U | level: raw / matched; U: dim 20 dB |
| y | stereo / mono output |
| [ / ] | visual sync −/+ 5 ms |
| f | fullscreen |
| F | pop out into a small window on top |
| C | compact mode |
| i | help |
| I | system info |
| esc | quit |

## More

[docs/NOTES.md](docs/NOTES.md) goes into how it all works, at length.

## License

MIT, see [LICENSE](LICENSE). The embedded font, DejaVu Sans Mono, has
[its own license](assets/DejaVuSansMono-LICENSE).

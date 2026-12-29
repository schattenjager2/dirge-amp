# dirge-amp

A music player for Linux that feels like a tape deck.

![dirge-amp in the Ice theme, with the goniometer and scope](docs/deck-ice.png)

Drop in an album, a few files or a playlist. It plays through, gapless, and
stops. There's no library and no queue.

The tracks are spliced together into one long tape. Hold the arrow keys to
wind through it, and you'll hear it run from one song straight into the next,
forwards or back.

While it plays you get a goniometer, scope, spectrum, spectrogram and
loudness meters, all drawn straight from the signal. You can also scratch,
play backwards and change the speed.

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

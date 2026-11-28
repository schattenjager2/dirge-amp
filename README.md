# dirge-viz

A measurement-grade music visualizer: goniometer (vectorscope) with a
physically modeled CRT beam, stereo correlation meter, and either a calibrated
log-frequency spectrum analyzer or a dual-trace waveform scope. Built for watching, OBS capture, and live use.

## Run

```
cargo run --release -- path/to/set.wav      # or drop a file on the window
cargo run --release -- --canvas 1920x1080 file.wav
```

Accepts WAV, FLAC, MP3. Rendering happens on a fixed-size canvas
(default 3840x2160) that is filtered down to the window, so a 1080p capture
is supersampled and the look doesn't change with window size.

## Keys

| key | action |
| --- | --- |
| space | play / pause |
| left / right | seek 5 s (shift: 30 s) |
| home | back to start |
| tab | layout: both / left / right |
| w | right panel: spectrum / waveform scope |
| b | scope timebase 5 / 10 / 20 / 50 / 100 ms across the screen |
| r | scope trigger: free-run / triggered |
| a | acquisition: sample / average / envelope |
| A | average / envelope depth: 4 / 16 / 64 / 256 sweeps |
| m | scope lanes: L/R or mid/side |
| c | scope CRT phosphor: physical beam with persistence (uses `p`) |
| up / down | beam brightness |
| z | zoom 1x / 2x / 4x (both scopes) |
| p | persistence 15 / 35 / 100 / 300 ms |
| t | spectrum tilt 0 / 3 / 4.5 dB/oct |
| o | spectrum smoothing off / 1/24 / 1/12 / 1/6 octave |
| g | grid on/off |
| f | fullscreen |
| [ / ] | visual sync -/+ 5 ms |
| i | show / hide on-screen help (with current settings) |
| esc | quit |

## Hacking on the look

Shaders in `shaders/` hot-reload on save while the app runs. A shader with an
error is reported in the terminal and the last working version stays on screen.

- `beam.wgsl` — scope beam (time-integrated moving Gaussian spot) and persistence
- `gonio.wgsl` — scope panel, graticule, correlation meter
- `spectrum.wgsl` — spectrum panel and grid
- `wave.wgsl` — dual-trace waveform scope (L upper lane, R lower)
- `present.wgsl` — downscale, sRGB encode, dither

## Accuracy notes

- Spectrum: 8192-sample Blackman-Harris window centered on the audible sample,
  4x zero-padded. A full-scale sine reads 0 dBFS (checked by `cargo test`);
  tilt pivots at 1 kHz.
- Scope: every sample is drawn, Lanczos-3 upsampled 4x between samples. Outer
  diamond = digital full scale; inner = -6 dBFS. Mono is vertical.
- Waveform scope: lane centers are zero, outer lines full scale, inner -6 dBFS.
  Triggered mode locks to the steepest rising zero crossing of the low-passed
  mid signal within the previous 30 ms.
- Acquisition modes follow digital storage scopes. Average is a cumulative
  mean for the first N sweeps, then a running mean over N; it only resolves
  structure when sweeps are trigger-locked (in free-run it smears, as on real
  hardware). Envelope captures extremes instantly and relaxes over N sweeps.
- Mid/side lanes: mid = (L+R)/2, side = (L-R)/2, same full-scale lines.
- Playback runs at the file's native sample rate when the device allows it.

## Env vars

- `DIRGE_STATS=1` prints fps and analysis cost every 2 s
- `DIRGE_KEYS="w r a"` presses those keys at startup (scripted testing)
- `DIRGE_MUTE=1` plays silently (the clock still runs), useful for testing

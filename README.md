# dirge-amp

A music player that plays one tape at a time and shows you what's on it.

![dirge-amp playing an album: goniometer, two-channel scope, meter strip, file card](docs/deck-ice.png)

You put a tape in the deck: an album folder, a few files, a playlist or a
DJ set. It plays through, gapless, and then the deck stands empty until
you go back to the shelf for another. There's no library, no queue and no
"up next" pane. Choosing the next record is part of listening, as on a
turntable.

While it plays, every panel is an instrument, not a visualizer: a
goniometer with a modeled CRT beam, a triggered two-channel scope, a
calibrated spectrum, a spectrogram or RTA bars, true-peak and EBU R128
loudness meters, and a file card that says exactly what's playing (format,
bit depth, rate, the output path, and whether it's resampled). Nothing is
generated or beat-synced for effect: what's on screen is the signal. The
transport is a turntable's: scratch, cue, wind, varispeed, 45-at-33. There
are no EQs, filters or effects. Between the file and the speakers there's
only the level (raw unless you ask for a loudness match), the speed you set,
a mono switch, and resampling where the output runs at another rate. The
card says when any of these is on.

![The Stereo Pair theme: the overview as a waveform coloured by frequency band, goniometer, RTA bars](docs/deck-stereo-pair.png)

This is one person's daily player, built to taste and shared as is: it
works nicely for me, your mileage may vary. It's written for Linux (X11,
PipeWire or ALSA) and a GPU with Vulkan or OpenGL. It may build elsewhere,
untested. Issues are welcome, but no promises.

## Run

```
cargo run --release -- path/to/set.wav      # or drop a file on the window
cargo run --release -- --canvas 1920x1080 file.wav
cargo run --release -- --tempo a.mp3 b.wav  # print tempo analysis and exit
```

To launch it like any other program (the desktop menu, and the file
manager's Open With for audio files, playlists and folders):

```
cargo build --release
packaging/install-local.sh      # packaging/uninstall-local.sh takes it out
```

That puts `dirge-amp` in `~/.local/bin` (a link to this checkout's release
build, so rebuilding updates it), a menu entry and its icon under
`~/.local/share`. It doesn't make itself the default for anything. A file
it couldn't play, or anything else that goes wrong, is said on the file
card as NOTE (and in more detail on stderr).

On a Wayland desktop (GNOME, KDE and others) it runs through XWayland, so
that albums can still be dragged onto it from the file manager.

There is one deck: launching it again while it runs (the menu, Open With,
the command line) hands the new files to the deck that's open, as if they
were dropped on its window, and launching it with nothing brings that deck
forward. `DIRGE_SEPARATE=1` opens a separate deck anyway.

Accepts WAV, AIFF (and uncompressed AIFF-C), FLAC, ALAC (.m4a), MP3. AIFF is read by the
program itself rather than the decoding library, whose AIFF reader (as of
symphonia 0.5.5) reads 8 bytes past the sound data (a frame or two of the next
chunk played as noise, or the last packet lost where the sound ends the file)
and skips the ID3 chunk where an AIFF's tags and cover live; checked against
real files sample for sample. Rendering happens on a fixed-size canvas
(default 3840x2160) that is filtered down to the window, so a 1080p capture
is supersampled and the look doesn't change with window size. On X11 the
window keeps the canvas's shape as you resize it (an ICCCM aspect hint the
window manager enforces), so the canvas always fills it; maximised, full
screen on an odd-shaped screen, or on Wayland, it is letterboxed instead. Minimized, it
draws nothing (the tape plays on, through its splices; the instruments pick
up from the record's place when the window comes back).

## Keys

| key | action |
| --- | --- |
| space | play / pause (tap); hold for the tape: ↑ ↓ cue, release to drop the needle, esc cancels |
| left / right | jog 5 s along the tape (shift: 30 s), across splices into the next or last track; hold: cue / review (shift: fast wind) |
| home | back to start |
| delete | eject: the tape comes out and the deck stands empty, as at launch (see below) |
| q / Q | back to the mark / mark this place (one mark, anywhere on the tape) |
| mouse | hold the overview strip: hand on the record (drag to scratch / scrub; throw it and it coasts, playing or paused) |
| double-click | on the overview: drop the needle there (past a splice: on that track) |
| wheel | on the overview: jog 1 s of tape per notch (down: forward, up: back; across splices) |
| right-click | on the overview: its span, 15 s / 30 s / 1 min / 2 min (as N) |
| , . < > | varispeed −/+0.1%, −/+1% (±8% range) |
| / | reverse |
| ; | back to 1x |
| ' | platter: normal / 45 played at 33 (−25.9%) / half speed |
| tab | layout: both / left / right |
| l | left panel: goniometer / polar / phase portrait / sample histogram / cycle return map / album art |
| d | phase portrait delay: 0.5 / 1 / 2 / 5 / 10 ms; histogram window: 0.5 / 2 / 10 s / whole file |
| s | histogram scale: linear / log (dBFS) |
| w | right panel: spectrum / waveform scope / spectrogram / bars (RTA) |
| b | scope timebase 5 / 10 / 20 / 50 / 100 ms across the screen; spectrogram span 5 / 10 / 20 / 60 s; bars: ⅓ octave / octave |
| r | scope trigger: free-run / triggered / triggered on the low band; bars: response fast (125 ms) / slow (1 s) |
| a | acquisition: sample / average / envelope |
| A | average / envelope depth: 4 / 16 / 64 / 256 sweeps |
| m | scope lanes: L/R or mid/side |
| e | band focus: full / low / mid / high / stack (both panels and the correlation meter) |
| c | scope CRT phosphor: physical beam, as sharply focused as the vector trace, brightness from dwell time, with persistence (uses `p`) |
| h | theme: Ice / P31 / P7 / Stereo Pair / Sodium / Plotter / Bitmap |
| v | meter strip on/off |
| n / N | overview: dot matrix / waveform / frequency bands / off; N cycles its span: 15 s / 30 s / 1 min / 2 min |
| j | file card on/off |
| x | metronome on/off: a ball meeting a wall on every beat of the measured grid |
| k | keep: add / remove the track on today's shortlist (M3U8) |
| up / down | beam brightness: thirds of a stop either side of the default (three presses, twice the light), from −6 to +4 stops |
| z | zoom 1x / 2x / 4x (both scopes) |
| p | persistence 15 / 35 / 100 / 300 ms |
| t | spectrum tilt 0 / 3 / 4.5 dB/oct |
| o | spectrum smoothing off / 1/24 / 1/12 / 1/6 octave |
| g | grid and axis labels on/off |
| f | fullscreen |
| F | pop out: a small window kept on top in the screen's corner; again to return |
| C | compact mode: overview, one instrument (w: bars / waveform), the card folded |
| u / U | listening level: raw / level matched; U dims 20 dB |
| y | output: stereo / mono (both speakers get (L + R) / 2; the instruments still show the file; not saved) |
| [ / ] | visual sync -/+ 5 ms |
| i | show / hide on-screen help (with current settings) |
| I | sys-info: memory, the track's file, the audio path, frame timing, GPU, build (see below) |
| esc | quit |

## Themes

Each theme models a real display technology: its color and how it responds
to signal. Themes never change geometry, scales, or brightness ordering, and
there are deliberately no nostalgia effects (scanlines, curvature, vignette,
noise, flicker, chromatic aberration).

| theme | reference | behavior |
| --- | --- | --- |
| Ice | modern lab analyzer | cool, neutral; hot traces go white; as a colour scope's channels, the right channel (the scope's lane, the R meter bar) turned a little toward lavender, at the same lightness (nothing else is channel-coloured; the loudness bars are the sum) |
| P31 | green phosphor of classic analog scopes | stays green when hot; green is where the eye resolves most detail in dim light; a monochrome display, so album art shows as its brightness in the phosphor's light, as on a green-screen monitor |
| P7 | two-layer radar phosphor | fast blue-white flash plus slow yellow-green afterglow (4x the persistence time): hue shows the signal's age; a monochrome display, so album art shows as its brightness in the flash's light, and when the cover changes the old one lingers as a yellow-green ghost, fading to a tenth in 1.5 s (P7 drew radar and vector graphics, so a cover on one is a what-if, worked from its physics) |
| Stereo Pair | channel color coding, RCA convention | right red, left blue; goniometer beam hue follows stereo position; mid/side lanes: mid neutral, side between |
| Sodium | amber gas discharge | narrow-band amber that deepens rather than whitening |
| Plotter | pen plotter on slate-grey chart paper (the light theme, kept well below white to avoid glare) | ink absorbs light (Beer-Lambert): slow pen movement pools darker, crossings darken; peak hold in red pen; as a two-pen recorder, the right channel (the scope's lane, the R meter bar) in an oxblood ink, as dark as the left's blue-black |
| Bitmap | 1-bit bitmap display, white on black | every pixel fully on or off; greys are the share of pixels lit (8x8 ordered dither on the perceptual scale, fixed to the screen, so a still picture never crawls); its pixel is a 1080-line display's, so a sharper screen draws it in blocks; levels by brightness as a single-color phosphor (no hue: stereo position isn't colored); two exceptions, drawn in smooth grey: text, at the screen's resolution so the small type stays legible (axis labels knocked out of what's under them), and the dot displays (dot-matrix overview, metronome, strobe), where dithered moving dots would shimmer |

## Meter strip

- **L / R**: true peak (4x oversampled, so intersample peaks count) as the
  dim bar with IEC-style fall (20 dB / 1.7 s) and a 2 s peak hold; RMS over
  300 ms as the bright body. Above -1 dBTP the peak shows in the warning
  color; the lamp above each bar lights for 3 s after a peak over 0 dBTP.
- **M / S**: ITU-R BS.1770-4 / EBU R128 momentary (400 ms) and short-term
  (3 s) loudness, K-weighted; M shows its maximum since load (or last seek).
- **Readouts**: M and S live; I (gated integrated loudness), LRA (EBU Tech
  3342 loudness range), TP max and PLR (true peak minus integrated) are
  computed over the whole file in the background after loading (about 3 s
  per hour of audio), so they describe the entire track or set.
- One scale serves dB and LUFS: 0 to -24 gets the top 70%, -24 to -60 the rest.
- Tests check K-weighting against the standard's 48 kHz coefficients, the
  EBU Tech 3341 -23 LUFS reference tone (44.1 and 48 kHz), and true-peak
  detection of a peak that falls between samples.

## Overview waveform

A tall dot-matrix amplitude envelope across the top (the panels sit below
it, the card and metronome beneath them), scrolling past a fixed
center playhead like a DJ deck's waveform: played audio to the left at full
brightness, upcoming audio to the right, dimmer. Each column covers a fixed
slice of track time; dots grow from the center line, dim out to the slice's
peak and bright out to its RMS (the same language as the meter strip), with
the outermost dots partially lit so levels aren't rounded. Linear amplitude,
as in DJ software. Computed from 10 ms blocks in the background analysis pass.
Unlit dots stay faintly visible, like a real dot display: plainly on a cold
deck, a panel in room light, and receding when a tape goes in, as the eye's
contrast falls to the lit dots beside them; the matrix comes into focus over
about the overview's warm-up (the metronome's and the strobe's dots with it;
**g** still turns off the matrix's and the metronome's). In Stereo Pair each column's hue shows its
stereo balance.

### One tape, no cuts

The overview is laid out in tape time, not track time, so a tape runs past
the needle as one strip: the next track's head comes up from the right
while this one plays out, and the last one's tail runs on to the left after
the join, its columns never re-gridded (a column straddling a join takes in
both sides, as the tape does there). Each splice between tracks is marked
by a hairline, a shade fainter than the playhead: honest about where one
file ends and the next begins. The hand on the record stops there, as at a
record's edge, and a double-click past it drops the needle on that track,
at that moment. Going back over a splice to hear a transition again is
instant: the track last left is kept decoded with its analysis, as are the
tracks either side of the needle (up to four decoded tracks in memory, about
100 MB each for five minutes at 44.1 kHz), and
when the tracks share a sample rate the record changes under the needle
inside the running stream, at the next audio buffer, with no gap in the
output: only the cut. The arrow keys jog along the tape the same way (5 s,
or 30 s with shift), so tapping ← walks back through a transition; at the
tape's very start or end they stop there. (Changing tracks from the list,
below, goes the same way.)

Every track on the tape is surveyed in the background when it's dropped,
nearest the needle first (an album in about 3 s; the same pass measures
the tape's loudness for level matching). Before and after the tape, the
strip is empty leader, and where it meets the programme there's a double
bar, as at the end of a score: thin on the splice, thick out in the
leader (thin then thick at the tail, mirrored at the head), so either end
reads at a glance. Each is drawn once the survey has placed it: the tail
appears when every track's length is known. Tracks at different sample rates still splice in
time (their join in playback isn't gapless: the stream reopens).

### Cue, review and fast wind

A tap on ← or → jogs; holding it winds the tape, as on a cassette deck's
cue and review. The press still jogs at once (so a tap stays a tap), and
past a quarter second the wind motor takes over: the tape gathers speed
in an S, slow off the mark and then climbing, up to 8x (the hand's own
limit), heard all the way, 12 dB down (as decks did: chipmunked tape isn't
the listening, and it's shrill; the card's LEVEL says `cue`). Let go and
the motor brings it back to the set speed within a quarter second.
Holding shift too lifts the tape off the heads, as a reel-to-reel's
lifters do in fast wind: silent, the instruments flat (nothing is on the
heads), the overview streaming past, climbing to 60x. Let go and the
heads come straight down (a 15 ms fade, never a click) and it plays from
there. Shift can come and go mid-wind: the heads lift and land under it.

The wind runs on across splices, either way, gaplessly: the tracks either
side are decoded and queued (as soon as the wind starts), and the audio
callback carries straight on into the next one's head or the last one's
tail, sample for sample, at speed. (Across a change of sample rate it
waits at the splice, the wind's speed held, while the stream reopens.) At the
tape's head and tail it stops at the double bars. Play / pause is left
as it was: winding a stopped tape spools it and leaves it stopped.

Each splice that passes the needle in a wind flashes the whole dot
matrix once (half as bright as a tape going in, and gone in a quarter
second), so tracks can be counted going by, the way a deck's music
search counts the gaps, without looking down at the card: from track 1,
two flashes and it's on track 3. Only in a wind; played through, a
splice passes quietly. Meanwhile the overview is drawn as the eye sees
the tape go by: in cue the lamps draw out into short dashes along their
travel (sharp dots stepping a column a frame would strobe), and with the
heads lifted the matrix runs as a ticker, its lamps standing still and
the picture stepping through them a column at a time.

### The mark

`Q` marks the place under the needle and `q` goes back to it, like the
counter memory on a cassette deck or return-to-zero on a reel-to-reel: a
passage to hear again, a transition to study. There is one mark, never a
bank of cues: this is for listening, not performance. It's a place on the
tape (a track and a frame in it), so it holds through varispeed, platter
speed and reverse, and going back to it crosses splices the way a
double-click does (instantly, for the track just left). Going back moves
the tape, not the transport: playing, it plays on from the mark; stopped,
the needle waits there. The overview shows it as a small notch at the top
and bottom edges (the listener's own mark, not the tape's, so never a
hairline like a splice), and the J-card as MARK, with the track when it's
on another. It lasts as long as the tape: a new drop clears it, and it's
never saved.

### Waveform

The second overview mode (`n`) is the tape as a waveform, with a DJ deck's
band colouring: drawn the way a sample editor draws it, crisp, and coloured
by what's sounding, so a kick, a hat and a vocal read at a glance.

- One column a canvas pixel, each exactly the stretch of tape under it,
  from a 2.5 ms analysis made for it (per channel: the sample peak and the
  RMS; per band: the RMS). Columns are hard-edged, never interpolated, and
  their edges are fixed in tape time, so nothing shimmers as it scrolls.
  Moving fast (a scratch, a cue), it's drawn as the eye sees it go by, as
  the dots are, but with a shorter shutter: spread along about a third of
  the frame's travel (the dots take all of it), enough that the fine
  columns don't judder and break up, and no more, so they stay clear. The
  rails and playhead, the glass, stay sharp.
- A tape dropped in shows at once, ruled and running (its splices, ends
  and timing marks need no analysis), and the waveform prints in from the
  file's start as the analysis gets through it, a piece every tenth of a
  second: the empty stretch is exactly what hasn't been measured yet. (The
  lanes do the same.)
- The left channel up from the centre line, the right down. The peak is
  the outer edge, dimmer; the RMS the body, in full. Linear, full height at
  full scale, no per-track gain: a brickwalled master is a slab with its
  body inside it, as it is.
- Colour is the column's balance of the three bands (the lanes' crossover,
  246 Hz and 2.5 kHz) against music's usual balance: each band's share of
  the column's energy mixes the theme's band colours, brought up to full
  brightness (a quiet column is shorter, not muddier). Music carries far
  more in the lows (on real records the highs sit 7 to 17 dB under them,
  so measured flat nearly everything mixes to the low colour), so the
  bands are compared as music's long-term spectrum has them: falling 4.5
  dB an octave (the spectrum's default tilt), the mids raised about 5 dB
  and the highs about 10 before they mix. A fixed reference, the same for
  every record: a column at the usual balance mixes to neutral, and leans
  to a band where that band is louder than music usually is there. Kicks
  and 808s go to the low colour, hats to the high. The heights stay true
  amplitudes, and the lanes stay unweighted. A blend can't be read back
  into exact band levels (strong mids and equal lows and highs can mix
  alike): that's what the lanes are for. Themes with distinct band colours
  (Stereo Pair, Plotter, Ice) show it most; single-colour
  phosphors show the balance as a shade.
- With the grid on (`g`), the strip is ruled like chart paper: rails at
  full scale top and bottom (a brickwalled master presses against them),
  and timing marks hanging off them, fixed to the tape so they scroll with
  it. They count from each track's own start, as the card's clock does: a
  short tick every second (2 s at the 1-minute span, 5 s at 2 minutes) and
  a long one every 10 s (30 s at 2 minutes); at a splice the next track's
  start afresh, and the leader has none. In a wind or under the hand they
  show the tape's speed even through silence.

### Frequency bands

The third overview mode is the analytical one: three lanes, HIGH / MID
/ LOW top to bottom, like a multi-channel chart recorder, so the kind of track
reads at a glance. A four-on-the-floor kick is an even fence in LOW, hats a
fine texture in HIGH, breakbeats irregular spikes, ambient a smooth swell with
the upper lanes nearly empty.

- Bands are the same zero-phase crossover as the scope's band focus (246 Hz
  and 2.5 kHz), computed for the whole file in the background pass.
- Each column is the loudest 10 ms RMS of that band within its slice of
  track time, so transients stay sharp at the 2-minute span.
- No column is finer than three of those 10 ms blocks: at the 15 s span the
  lanes draw fewer, wider columns (about 500 across), since finer ones
  would hold one block or two by the arithmetic, a texture that isn't the
  music's. The dot matrix (about 60 ms a column at 15 s) is unaffected.
- Fixed scale, -36 to 0 dBFS RMS, with no per-track gain: quiet music looks
  quiet. With the grid on, each lane shows its baseline and the -18 dB line.
- Lanes are told apart by position, so every theme reads; color is a second
  cue. Ice colours them for legibility: soft coral lows (its one warm
  colour's family), white mids, blue highs; single-color phosphors (P31,
  Sodium) separate the bands by brightness, P7 puts its slow yellow-green
  layer on the lows, Stereo Pair
  uses its red and blue (warm lows, cool highs, as in DJ software), and
  Plotter draws with red, black and blue pens.

## File card

A small spec block in the bottom-right margin, like the label on a tape: the
title (from the file's artist/title tags when present, else the file name),
a hairline rule, then FORMAT, ENCODER (MP3s with an encoder's info tag),
RATE, CHANNELS, OUTPUT, LEVEL, TEMPO and TIME (and MARK, when one's set).
Everything except TEMPO is read from the file, the hardware or the playback
clock:

- Lossless files show the bit depth the file declares (`24-bit PCM`,
  `32-bit float`, `16-bit` for FLAC).
- Lossy files show the average bitrate over all audio packets, measured while
  decoding. `VBR` is shown when packet sizes vary by more than a CBR stream's
  padding byte (middle 90% of packets).
- ENCODER is what an MP3's info tag (the Xing / Info header and LAME's
  extension in its first frame) says about how it was made: the encoder,
  its mode (`CBR`, `ABR 192`, `V0`, `preset standard`) and its lowpass
  filter, e.g. `LAME 3.100 · V0 · lowpass 22.1 kHz`. The lowpass is the
  shelf the spectrum shows, where the encoder cut everything above it.
  Only what the tag says: FFmpeg writes the tag with the settings empty,
  so it reads just `FFmpeg`; with no tag there's no field.
- CHANNELS is the file's own count; playback uses the first two, and mono is
  played on both sides.

Two quiet signs of the tape, for a glance from across the room (no playlist,
no seekbar):

- A dim **[+]** after the title: there's more on the tape after this track.
  It's gone on the last one.
- The rule under the title is the take-up reel: a slightly brighter stretch
  fills it from the left as the tape plays, by time over the whole tape (a
  lone file is its own tape), so you can see the end of the side coming. No
  marks, no numbers, nothing to click. If any track's length is unknown it
  stays a plain rule rather than guess.

It's hidden when the bottom margin is too small for it.

With nothing loaded, the card reads **NO TAPE** and what it takes (drop
audio, a folder or a playlist), and beside it **HELP** **i**: a legend, as
on a deck's lid, for whoever wants the way in (gone once a tape is in, when
the card is the tape's); while a drop is being read it reads
**LOADING**. The instruments stay on, idle, like a deck waiting for a
cassette: they're fed silence on a running clock, exactly as when a tape is
paused, so each shows what it shows with its input unplugged: the beam
parked as a spot at the centre of the goniometer (polar, phase portrait),
the scope sweeping a flat line, the bars and meters at their floor, the
overview's unlit dots. The spectrogram, drawn in tape time, stands still and
silent, as a stopped tape's does; the histogram (nothing read yet) and the
return map (no cycles) show their empty graticules. Cold hardware until a
signal brings them up. Meanwhile the dot matrix runs its
lamp test, the program a display's driver runs to show every lamp works.
One lamp at a time (as a driver lights them, to find a dead one and stay
within its current) steps from lamp to neighbouring lamp along a path
through the whole grid, at 1.2 s a row's worth of lamps however wide, each
lamp cooling for an instant as the scan moves on, so the eye sees a quick
spark with a short tail. At the last lamp it turns and walks the same path
back; the display rests dark for a moment; then the next path. There are
six, shuffled: each round plays all of them in a fresh order (never the
same one twice running), drawn anew whenever the deck stands empty:
rows (along the top, back along the next, on down), diagonals (the zigzag a
JPEG block is scanned in: slanting strokes ricocheting between the top and
bottom edges, working across), a spiral (ring by ring to the middle, and
unwinding), columns (down one, up the next, across), a meander (a fret:
snaking through one square block after another), a stitch (a tight zigzag
two lamps wide, down and up, like a sewing machine working across). (A
seventh, the worm, a route through a maze carved afresh each round, is
shelved: its code is kept, out of the shuffle.) Every path has every lamp on it once, each
step to a neighbouring lamp, so each takes the same time. The metronome and the strobe's
strip stand cold too (unlit dots, the metronome's walls dark), and at power-on
each runs a quick test of its own alongside the matrix's first pass: one lamp
across the strip and back, then dark, leaving the idling to the matrix. No needle is drawn: there's
no tape to be at. It stops the moment a tape is on its way, and runs only
on an empty deck: a tape played out stays in, dark (**delete** ejects it).
Eject pulls the tape from the head: the sound stops at once, the card's frame
and every lamp of the dot matrix flash once and fade (the drop's latch let go:
one flash, no dark beat, a slower fall, so it can't be taken for a glitch or a
drop), the instruments run down as after the music stops, the card reads NO TAPE, and a moment later
the lamp test comes back. Everything held for the tape is let go (the
decoded tracks, the survey, the analysis, the audio stream) and the memory
given back to the system, so a deck left empty holds about what it did at
launch. The settings and the shortlist stay. When a tape goes in it plays at
once, and the overview comes up as soon as its envelope is measured (about
half a second; the band lanes wait for the band split), warming up over a
third of a second rather than popping in.

In a small window the card is drawn larger than its design size, so its
values stay at least 13 px tall on screen (as far as the margin allows);
everything else scales with the window as usual.

## Album art

The last left-panel mode (**l**) shows the track's album art, as it is. It
comes from the file's own tags first (the front cover embedded in an MP3's
ID3 or a FLAC's picture block, else its first picture), then from an image
in the track's folder, by name in a fixed order (`cover`, `folder`, `front`,
`album`, `albumart*`), else the folder's only picture if it has just one.
Nothing is guessed among several; with none, the pane says **no art**.

It's never stretched, cropped or tinted, in any theme: larger than the
pane, it's scaled down to fit (Lanczos, in linear light, so fine contrast
doesn't darken); smaller, it's enlarged by whole multiples of the screen's
pixels with no smoothing, so a small picture looks small and crisp. The
caption says what it is, like the card: `1400 × 1400 · JPEG · embedded`,
`600 × 600 · JPEG · cover.jpg`. JPEG and PNG, with camera rotation flags
honored. When the track is tagged with its album, the title goes above,
a shade brighter, as on a sleeve, with its year when that's tagged too
(`Chá Preto · 2024`; the release date's year, else the original's).

## Pop out

**F** shrinks the window to 640×360 in the screen's bottom-right corner, with
no frame, kept above other windows, for having it on while you work
(picture-in-picture). Drag anywhere to move it, except the overview strip,
which stays a hand on the record; drag an edge or corner to resize it. The
cursor hides when still, as in fullscreen. **F** again puts the window back
where and how it was; **f** goes fullscreen from either. The view itself is
the same, only smaller (the file card is drawn larger to stay readable);
**tab** down to one panel for a quieter corner.

With no frame of its own, the window's edge is finished as a case's: the
canvas's background is already the chassis the screens sit in, so it only
gets an edge, a line darker than anything around it (parting it from a
bright desktop) and a hairline inside a little lighter than the chassis
(parting it from a dark one). Each is a logical pixel wide, the same on all
four sides, and quieter than the panels' own rims; each theme has its own
(Plotter: a dark rule and the board a shade lighter; Bitmap: a dotted rule).
With a title bar or full screen, the window manager's frame or the monitor's
bezel does that job, so there's no edge.

The dot displays keep their dot size, as a physical panel would: in any small
window the overview and the metronome keep their dots at least 5 and 4 px
apart, so the overview shows fewer, coarser columns over the same span (each
covers a longer slice of the track) instead of shrinking into a shimmer; the
metronome keeps all its dots
and draws them larger. Band lanes do the same at 2 px per column, and the bars'
segments at 5 px: a small window gets 3 or 6 dB segments instead of 1.5. Full-size
windows are unchanged.

## Compact

**C** turns the deck into its daily driver, for a small window: the overview
across the top at a working size (the platter you touch: hold it to scratch,
double-click to drop the needle), one instrument, and the file card folded
into two rows, flush right beneath. **w** picks the instrument, one of two:

- **bars**: the same bars as the full layout (**b** and **r** set their bands
  and response for both), like an old receiver's display.
- **waveform**: one lane, the mid signal (L+R)/2, triggered, 20 ms across.

**C** also shrinks the window to 640×360 where it is, and **C** again puts
back its size before (maximized, if it was); fullscreen or popped out (**F**),
only the layout changes. Started in compact mode, the window opens small.
The overview is never off in compact mode (**n** still picks dots or bands;
the band lanes are captioned H / M / L there, to stay legible).
The meter strip, metronome and left panel stay with the full layout, and
none of its settings change: **C** again brings it back as it was. Compact
mode is independent of **F**, so a popped-out window can be either. The
card's values and the instrument's labels are drawn larger as the window
shrinks, within a share of the height that leaves the instrument most of it.

## Hand on the record

The one mouse control: press on the overview strip and you've put a hand on
the record. The pointer says so: an open hand over the strip while there's a
tape in, closed while you're holding it. It stops under your hand; dragging moves it, left to play forward
and right to pull it back (backwards), at whatever speed your hand moves, so
you can scratch, scrub, or rock a beat back and forth. Holding still is
silence, as with a held record. Let go and the record keeps the speed your
hand gave it while the motor pulls it back to normal, 1x per 0.15 s, like a
high-torque direct-drive deck: a throw carries on, then settles. While
paused, dragging still sounds (cueing by hand), and a throw has the same
weight: the record coasts and the motor brings it to a stop at the same
rate, leaving it paused.

- The hand moves the record 0.6 s per 100 px, whatever the overview's span,
  about how far a hand moves vinyl; the waveform shows where the record
  really is. Long jumps are what the seek keys and the tape are for.
- The audio callback steers the platter after the hand sample by sample
  (hand velocity plus a 20 ms catch-up toward where the hand holds it,
  through 8 ms of smoothing), so speed changes don't step or crackle. The
  record keeps within about 25 ms of the hand, less than 40 ms at a reversal.
- Reading at varying speed uses band-limited interpolation whose cutoff
  follows the speed exactly (see Varispeed), so fast spins don't alias.
  Once the record is back at speed it snaps back onto the sample grid:
  bit-exact playback again.
- Audio runs in small buffers (512 frames requested) so the record answers
  the hand quickly; the displays follow the record, backwards included (the
  goniometer beam retraces its path, the RTA hears the reversed audio).
- The tape has no walls between its tracks. Under the hand, or coasting
  from a throw, the record runs on across a splice into the next track (or
  back into the one before) as playback and the wind do: rock it back and
  forth over a join and you hear the transition scratched, sample-smooth
  through the join both ways. The interpolator and the instruments read on
  across the join into the neighbour's samples, as the speakers do, rather
  than into a moment of silence past a file's end (which leaves a tick, worst
  on cymbals and hats: about -24 dB on a 5 kHz tone). The hand keeps its
  place across the handover (the app follows a frame later, translating
  where the hand is into the new track's frames), the instruments run on
  through it rather than starting afresh, and a track let go as the record
  goes back is kept, so rocking over a join decodes nothing again. The walls
  that remain are the tape's two ends, and a splice into a track at another
  sample rate or one not decoded yet.
- A Pioneer DDJ-200, if one is plugged in, is a hand too (`src/controller.rs`): touch a platter's top and turn it (one turn is a 33 1/3 record's turn, 1.8 s), and either Play plays / pauses.

## Varispeed

Under the hood, from the keyboard only: `,` `.` move the speed 0.1% (`<` `>`
1%) within ±8%, the range of a Technics pitch fader; `/` reverses; `;` is 1x.
The motor takes the platter to the new speed at the same torque as play /
pause (1x per 0.15 s), so a reverse passes through a stop. Pitch and tempo
move together, as on tape or vinyl: there's no time-stretching. The speed
carries on into the next track and isn't saved between runs. The `i` pane
shows it, and the card's OUTPUT says so (`44.1 kHz · varispeed +4.0%`,
`· reverse`): off 1x, playback is no longer bit-exact. TEMPO stays a fact
about the file.

Under the pitch, `'` sets the platter's speed: normal, a 45 played at 33
(33⅓ / 45 = exactly 20/27, −25.9%: the move New Beat came from), or half
speed (exactly ½, an octave down), and round again. The pitch keys work
around it, as a turntable's fader does around its 33 or 45 (`;` sets the
pitch back to 0, keeping the platter's speed), and the motor slews there at
its usual torque. The card says `· 45 at 33` or `· half speed` (`· half
speed +1.2%` with the pitch moved). The instruments go down with it:
content above the file's top falls away (a 44.1 kHz file stops near 11
kHz at half speed), and bass slides below the 20 Hz the displays start at,
where it's felt more than heard, if the speakers go there.

The strobe window under the overview's left end shows it too, the way a
turntable's strobe does: the platter's edge carries a bright and a dim dot
per 1/120 s of tape under a lamp flashing 120 times a second (a neon lamp on
60 Hz mains), so at exactly 1x the dots stand still, and off speed they
drift in proportion (+1%: 2.4 dots a second; +0.1%: one dot every 4 s),
backwards when slow.
Under a hand or the motor's ramps they shimmer and jump; paused, or at
exactly -1x, they stand still, as a real strobe's do. With no tape in, the
lamp is off. Beside it, in the margin in line with the band captions, a
pitch readout gives the set speed as a turntable's does: `0.0%`, `+0.5%`,
`◀ −0.5%` in reverse. At 45 at 33 or half speed the window shows that
speed's own row, as a platter has a row per speed: its dots stand still at
exactly that speed and drift with the pitch, and the readout leads with
the speed (`45→33 · 0.0%`, `½ · +0.5%`). (Compact mode leaves the strobe
out.)

- Playback interpolation (J. O. Smith's bandlimited interpolation: one
  finely tabulated Kaiser-windowed sinc, stretched to cut off exactly at the
  output's Nyquist frequency at every speed) is exact to -146 dB or better
  at every speed, flat to 20 kHz, with aliasing below -140 dB.
  `dirge-amp --resample-test` measures it against linear interpolation
  (what Mixxx plays through with keylock off). 1x and -1x are bit-exact.
- The instruments hear the speed: playing at speed s is the file stretched
  in time, so each measures the file as if its rate were rate x s, which is
  exactly what measuring the speakers' output would give. Spectrum, bars,
  scope, meters and the rest show what's heard; overview, metronome and the
  spectrogram's scroll stay in tape time. Loudness (momentary, short-term)
  is measured live, as heard. The bars and K-weighting are state-variable
  filters, so they follow speed changes smoothly instead of ringing.
- `dirge-amp --varispeed-test [FILE]` plays a tone chord (and FILE) through
  the real deck at ±4%, ±8%, in reverse, and at 45 at 33 and half speed
  (with the pitch at its ends), records what the speakers get, and
  compares each instrument with itself on the recording: tone peaks within
  0.05 dB, loudness 0.07 dB, bars 0.5 dB within ±8% (up to 1.5 dB at the
  slowest speeds, on a band's skirt next to a tone: the band filters run at
  the heard rate, and their skirts differ a little from the same filters
  at the device's).

## Listening level

The instruments describe the record; the listening level is how loud you
hear it, downstream of them, like a receiver's knob, so it never moves a
meter. The card's LEVEL field says what it is.

- **raw** (the default): the file's own level. Nothing is applied: the
  samples reach the output untouched.
- **matched** (**u**): the whole tape brought to -18 LUFS (the ReplayGain 2.0
  reference), so a brickwalled modern master and a dynamic old pressing play
  equally loud and the quiet one's dynamics come through. It's one gain for
  the tape, measured as one programme (every track's BS.1770 gating blocks
  gated together, as for album loudness), so an album's quiet interlude
  stays quiet next to its loud single. It turns down as far as it takes,
  but turns up only until the tape's loudest true peak would reach -1 dBTP
  (`+2.1 dB · peak` when that holds it back); a tape already over that
  isn't raised at all. The tape is measured in the background when it's
  dropped (the overview's survey: an album in a few seconds); playback starts at once at its own
  level (`···`) and glides to the matched level over 0.8 s, evenly in
  decibels, so the change is heard at one rate, not as a cut at its end.
  (Every level change glides this way, the keys' too, only quicker.)
- **dim** (**U**): 20 dB down from either, for the phone; again to come back.
  Not saved between runs.

One gain stage, at the very end of the playback path, after varispeed;
changes ramp in a straight line (30 ms for a key), so there's never a
click. Proven on the deck's own output (`cargo test level_matching`): a tape
of three tracks at different loudness measures -18.00 LUFS as a whole with
each track moved by exactly the tape's gain, and a boosted quiet tape's
true peak lands at -1.00 dBTP.

## Tape

While you hold files over the window, the file card (the tape's label, about
to be replaced) lights its border: a hairline frame and a faint wash, quick
to come, gentle to go if you drag away. When you let go, the frame latches:
it snaps bright and is gone in about 150 ms. It delays nothing; the music
starts as soon as it's decoded.

The overview answers too, since the tape lives in both places: its label on
the card, its reel on the strip you handle. While files are held over the
window every lamp of the dot matrix warms a little (in bands mode, the lane
baselines brighten), and the drop's latch blinks every lamp with the card's
frame, from the same value, so the two can't drift apart. On an empty deck
the lamp test powers down as the tape goes in: the lamp fades and the scan
coasts to a stop over the moment the tape takes to be read.

Drop several files (or a folder) and they load like a tape: track 1 starts,
and nothing about the rest is listed (the overview shows the tape running on
past the splices: see One tape, no cuts). Tracks play through in order and join
without a gap when they share a sample rate (the next track is decoded ahead
and the audio callback carries straight on into it, sample for sample);
played in reverse, the same back into the track before, from its end. The
tape stops at the end of the last track. Dropping again loads a new tape; a
single file is a tape of one.

Order comes from the files, not from how they were selected or dragged: disc
and track-number tags when every file has a track number, else file names
with numbers compared as numbers (2 before 10).

A playlist (.m3u / .m3u8, such as a shortlist, or one exported from Mixxx,
VLC or foobar2000) drops the same way and plays in its own order. Relative
paths resolve from the playlist's folder, `file://` entries are decoded,
streams are skipped, and entries that are missing or unplayable are left out
(the count is printed). Playlists inside a dropped folder are ignored, since
albums often carry one that only repeats their files.

To change tracks, hold **space**: the track list appears (titles and lengths;
the artist only when it differs between tracks), ▸ on the cue and • on the
track playing. When every track is tagged with the same album, it heads the
list as on a J-card (with the artist, when that's shared too); with any
doubt (an untagged track, a second album) there's no heading. After it, in
brackets, the line also gives the time into the whole tape and its total
(`Album [12:07 / 47:31]`), when every track's length is known. **↑ / ↓** move the cue while the music keeps playing;
**releasing space drops the needle** on the cued track (the current one plays
on until the new one is decoded, then cuts over). **Esc** while holding
cancels. A quick tap of space is still play / pause (it acts on release, once
it's clear it was a tap).

## Shortlist

Press **k** while a track plays to keep it; press again to take it back off.
Kept tracks go into an M3U8 playlist for the session, named by the date the
app started: `~/Music/Shortlists/2026-11-28.m3u8` (set `DIRGE_SHORTLIST_DIR`
to use another folder). The file is rewritten on every keep, so nothing is
lost if the app closes, and a later run on the same day picks it up.

Mixxx imports it directly (Playlists or Crates → right-click → Import), as do
VLC and foobar2000: absolute paths, one `#EXTINF` line per track with its
length and "Artist - Title".

Acknowledgement stays quiet: a ◆ before the title on the file card while a
kept track plays, and beside kept tracks in the tape pane.

## Tempo

TEMPO is measured from the whole file in the background after loading (about
a second; `···` until then). It's the one inferred figure on the card, so it
says when it doesn't know:

| Reading | Meaning |
|---|---|
| `126.00 BPM` | One steady pulse. Decimals show the measured precision: two places when sections of the file agree to ±0.005 BPM, fewer when they don't. Never rounded to a "nice" value. |
| `139.99 / 93.33 BPM` | A competing beat grid at 3:2 (triplet or dotted feel) holds across the file nearly as strongly. Both are shown rather than one picked. |
| `≈ 130 BPM · varies` | A pulse whose tempo moves (played live, drifting): local tempos spread more than 0.5%. |
| `—` | A pulse through less than half the file (ambient, beatless, rubato). No guess. |

How it's measured (`src/tempo.rs`):

1. **Onsets**: log-spectral rises every ~5 ms, in four bands (kick, body, mids,
   hats), each normalized so a broken pattern in one can't bury a steady
   pulse in another.
2. **Pulse**: the frequency whose first four harmonics are strongest in the
   average of 10 s window spectra (phase-blind, so edits and drift don't
   hide it). Each 10 s window is then scanned and refined: the local map of
   where there's a pulse and how fast.
3. **Refinement**: one beat grid fitted across the whole file with up to
   eight harmonics, trusted only when it agrees with separately refined
   sections and with the local median; otherwise the local median is used.
   The sections' spread is the precision.
4. **Convention**: the pulse is moved by octaves into 89-178 BPM, so dub reads
   140, DnB 172, house 124. Hip-hop at 85-88 reads double; a deliberate trade
   for club music.

### Metronome

The tempo measurement made visible, so it can be checked by eye. A small
single row of dots in the bottom-left margin (an LED strip): a
ball travels wall to wall in exactly one measured beat, so it meets a wall on
every beat of the grid behind the TEMPO reading, and the wall flashes. If the
reading is right, the ball hits the walls on the kicks for the whole track; if
it were wrong, you'd see it drift off within a few bars. **x** toggles it.

- **Steady reading, one grid across the file**: the grid's phase comes from
  folding the kick and body bands' onsets at the beat period (off-beat hats
  would otherwise pull it half a beat out). The ball keeps strict time.
- **"≈ · varies", or a steady tempo whose grid shifts (edits)**: each pulsed
  10 s window's own tempo and phase are linked into a tempo map, so the ball
  follows the band as it drifts.
- **"—"**: the ball lies still in the middle. Nothing to keep time to.
- **Focus**: how clearly each 10 s window hears a pulse at the map's tempo
  (its clarity, on a log scale, times its agreement with the map). Where it
  hears one, the ball is a single bright dot and the wall flashes hard; where
  it doesn't (an ambient intro, a breakdown), the ball spreads over several
  dots and dims, like an error bar, still swinging on the grid. It tightens
  back to a point as the beat comes in. A blurred ball is the grid carried
  through a passage the analysis can't confirm.
- It runs off the track position, so it follows a hand on the record too,
  backwards included. Beats are where the reading's octave puts them (dub at
  140, not 70); one beat per swing, no claim about bars or downbeats.

`dirge-amp --tempo FILE...` prints the measurements behind the reading for
each file and exits (pulse, precision, coverage, local spread, 3:2 score);
with `TEMPO_LOCAL=1` it also lists every window and the metronome's focus.

## Playback path

- The whole file is decoded to 32-bit float in memory (16- and 24-bit
  samples are represented exactly) and sent to the sound server unprocessed:
  no EQ, no volume scaling, no dither.
- MP3 is decoded gapless: the encoder delay and padding the file declares
  are trimmed, so tracks start and end where the original audio did.
- The stream asks for the file's own sample rate. If the device refuses, the
  app resamples with a Kaiser-windowed sinc (64 taps, about 90 dB stopband;
  error under -100 dB on a test sine) instead.
- PipeWire runs the hardware at a single rate by default (48 kHz on many
  systems) and silently resamples everything else. To let it follow each
  file's rate when nothing else is playing, add
  `~/.config/pipewire/pipewire.conf.d/rates.conf`:

  ```
  context.properties = {
      default.clock.allowed-rates = [ 44100 48000 88200 96000 ]
  }
  ```

  then `systemctl --user restart pipewire pipewire-pulse wireplumber`.
- The file card's OUTPUT field reads what the hardware is actually running
  at, from the kernel (`/proc/asound/*/pcm*p/*/hw_params`), polled once a
  second: "44.1 kHz · native" when it matches the file, "48 kHz · resampled"
  when something along the way converts it. Keep the output volume at 100%
  and set the listening level on the interface or amplifier, so the samples
  aren't scaled digitally.

## Sys-info

`I` lists the machine under the deck, in the help overlay's place (`i`
switches back to the controls), as a plain list read twice a second, most
important first. Every figure is read from the OS, a driver or the audio
stream, or measured in the program; nothing is estimated, and a figure the
system doesn't give reads "—" (or the line is left out) rather than a guess.
Paths are shown with your home folder as `~`, so a capture never shows your
user name.

- **Memory.** Resident and peak (`/proc/self/status`), split into heap &
  buffers, program & libraries and shared. The decoded tracks held, each
  once, by role (playing, ahead, behind, kept, loading), counted by
  allocation; the analyses (loudness, envelope, bands, histograms) and the
  covers likewise. The survey's progress, and how many tracks its workers
  hold decoded right now (not in the figures above). The GPU driver's own
  count of this process's graphics memory, by region (Linux DRM fdinfo; on
  an integrated GPU "vram" is a share of system RAM). CPU as a share of one
  core between readings (`getrusage`), the app's threads, and the
  machine's available memory.
- **Track.** The file and its size to the byte, split into the audio (every
  packet the container hands the decoder) and the rest (container, tags,
  cover, an MP3's info frame). The cover's size, format and bytes. The
  decoded size in memory (frames × 2 channels × 32-bit float). Format,
  codec, depth or bitrate, rate, channels, length; an MP3's encoder from its
  info tag. For a file with a bit depth (FLAC, WAV, AIFF), its packing: the
  audio's bytes against the PCM it holds at its own depth and channel
  count (a WAV or AIFF is 100%; a FLAC shows how well it compressed). The tape's
  length and size on disk.
- **Audio.** The stream as opened (rate, channels, sample format, whether
  it's resampled), the buffer asked for and whether it was granted, the
  frames each callback was handed and how many have run. The output delay
  ALSA reports at each callback; through PipeWire's ALSA plugin it reports
  none, and the pane says so rather than show 0 ms (and an empty buffer,
  which shows as a callback finding no delay left, can then only be counted
  where the delay is reported). The callback's work as a share of real
  time, average and worst. The path out: the app's ALSA device, the
  process holding the card (PipeWire, where it runs), the card. Then every
  running playback stream on the machine's cards, from the kernel
  (`/proc/asound`): format, rate, channels, who holds it, its period and
  buffer, and how much is queued at the card right now. The amp: gain,
  stereo / mono, speed.
- **Video.** Frame interval (average, worst, rate) over the last 2 s; the
  CPU time per frame in analysis, in recording the GPU's work, and spent
  waiting on the display (frames are paced by the display's refresh,
  FIFO). The display's refresh rate; the GPU, its driver and its busy time
  per engine (the driver's count); the window surface and the canvas
  (3840 × 2160, half-float) the panels draw at.
- **System.** Version, the commit it was built from ("+changes" if the
  tree differed), debug or release, the compiler; kernel, display server
  and desktop; processor; where settings and the shortlist are kept; uptime.

A list taller than the window is drawn smaller, to fit.

## Settings

The last-used settings are saved to `~/.config/dirge-amp/settings.conf`
(a plain `key value` file, safe to hand-edit) and restored on launch.

## Hacking on the look

Shaders in `shaders/` hot-reload on save while the app runs. A shader with an
error is reported in the terminal and the last working version stays on screen.
The shaders are also built into the program, so a binary moved off the machine
it was built on (or installed, or packaged) runs without the source tree; it
reads `shaders/` only where that folder is still there.

- `beam.wgsl` — scope beam (time-integrated moving Gaussian spot) and persistence
- `gonio.wgsl` — left panel graticules (goniometer, polar, phase, return map), correlation meter
- `spectrum.wgsl` — spectrum panel and grid
- `wave.wgsl` — dual-trace waveform scope (L upper lane, R lower)
- `present.wgsl` — downscale, sRGB encode, dither
- `spectrogram.wgsl` — spectrogram panel (analysis in `src/spectrogram.rs`)
- `overview.wgsl` — overview waveform
- `meters.wgsl` — meter strip (layout in `src/strip.rs`)
- `card.wgsl` — file card (layout in `src/card.rs`)
- `bars.wgsl` — bars / RTA (analysis in `src/rta.rs`)
- `hist.wgsl` — sample histogram (counting in `src/hist.rs`)
- Axis labels (spectrum: Hz along the bottom, -30/-60 dB at left;
  spectrogram: Hz at left) are rasterized once per layout in `src/labels.rs`
  and drawn in the grid color with a faint halo in the panel's own color.
- `common.wgsl` — shared theme "material" (emitted light vs. absorbed ink),
  prepended to the gonio, spectrum and wave shaders

## Accuracy notes

- Spectrum: 8192-sample Blackman-Harris window centered on the audible sample,
  4x zero-padded. A full-scale sine reads 0 dBFS (checked by `cargo test`);
  tilt pivots at 1 kHz.
- Scope: every sample is drawn, Lanczos-3 upsampled 4x between samples. Outer
  diamond = digital full scale; inner = -6 dBFS. Mono is vertical.
- Polar: angle = stereo position from mid/side (polarity folded into the
  upper half; mono straight up, L/R at 45 degrees, out-of-phase flat),
  radius = max(|L|, |R|), so the outer semicircle is digital full scale.
  Drawn as dots, since folding would otherwise create false connecting lines.
- Phase portrait: x = mid signal now, y = mid signal a fixed delay earlier
  (a delay embedding). Tones draw ellipses, harmonics nested loops, decays
  spiral inward, noise fills in. The delay is a fixed user choice.
- Band focus also filters the left panel and the correlation meter (stack
  shows full range there): the low-band goniometer and correlation are a
  direct "is the bass mono?" check.
- The instruments hear what the speakers do. When the output goes silent
  (paused, stopped at the end, or a hand holding the record still), they're
  fed silence on a clock that keeps running, so each settles the way it
  would after the music stops in a file: meters fall at their own rate and
  momentary / short-term loudness wind down to "—", the spectrum and bars
  release, the scope flattens to its zero lines, the beam collapses to the
  center and phosphor fades at its persistence. What describes the file or
  what's been played holds: integrated loudness, LRA, true-peak max, the
  overview, the card, the spectrogram's history, the metronome. When sound
  returns they carry on from there, at the record's real position.
- Waveform scope: lane centers are zero, outer lines full scale, inner -6 dBFS.
  Triggered mode locks to the steepest rising zero crossing of the low-passed
  mid signal within the previous 30 ms. Triggered on the low band (`trig
  low`), the crossing is found on the low band (below the crossover, 246 Hz)
  whatever's shown: the bass cycle holds the frame still and the rest of the
  sound rides on it, in its relation to the bass (as a scope's external
  trigger would, fed the bass). Shown full range, triggering on the trace
  instead lets the upper parts' crossings pull the start around.
- The scope reads out its settings like a real one: each lane's name (L / R,
  M / S, or HIGH / MID / LOW), and along the bottom the time per division,
  vertical gain, band, acquisition and trigger mode (`2 ms/div · ×1 · trig`).
  A ▸ just outside the frame marks the zero line of each lane the trigger
  watches; the sweep starts there, rising through zero (on the low band,
  only a lane showing it gets one). The graticule has two
  weights: frame, zero and full-scale lines at full weight, the divisions and
  -6 dBFS lines quieter, so the trace leads. Both hide with the grid (g).
- Acquisition modes follow digital storage scopes. Average is a cumulative
  mean for the first N sweeps, then a running mean over N; it only resolves
  structure when sweeps are trigger-locked (in free-run it smears, as on real
  hardware). Envelope captures extremes instantly and relaxes over N sweeps.
- Mid/side lanes: mid = (L+R)/2, side = (L-R)/2, same full-scale lines.
- Band focus: a 3-band crossover at 246 / 2484 Hz (Mixxx's default EQ split;
  change with `band_low_hz` / `band_high_hz` in the settings file). Low and
  high are 2nd-order Butterworth filters run forward and backward (zero
  phase, -6 dB at the crossover), mid is the remainder, so the bands line up
  in time with the full signal and sum back to it exactly. Stack shows all
  three (mono) like a mixer EQ column, triggered on the low band. Levels are
  true, not normalized, so a quiet band reads small; use zoom.
- Spectrogram: 4096-sample Blackman-Harris STFT, 4x zero-padded, 1024
  columns across the span and 768 log-frequency rows (20 Hz to 20 kHz),
  calibrated like the spectrum (tilt applies). Columns are anchored to track
  time, so the image doesn't depend on frame rate; after a seek, history is
  recomputed from the file and paints in right to left within a per-frame
  budget. Each cell also stores stereo position (R vs L power), which Stereo
  Pair shows as hue; P7 shows fresh signal blue-white settling to its
  afterglow; Plotter prints it like a sound spectrograph. Brightness is
  monotonic in level (gamma 2.2 from -90 to 0 dB; up/down adjusts).
- Cycle return map: rising zero crossings of the mid signal (after band
  focus, if on), timed to a fraction of a sample by linear interpolation
  between samples. Each cycle's frequency (x) is plotted against the next
  cycle's (y) as a beam dot, on log axes from 20 Hz to 20 kHz; persistence
  applies. The diagonal is where a cycle is as long as the one before it: a
  steady tone is a single point on it, a glide slides along it, vibrato is a
  short streak along it, alternating long/short cycles (strong harmonics)
  sit symmetrically on either side, and noise scatters. On a dense full mix
  the crossings are dominated by the highs; band focus on low or mid shows
  the bass or a lead. Pairs outside 20 Hz-20 kHz aren't drawn. In Stereo Pair
  each dot's hue is its cycle's R vs L energy.
- Sample histogram: how often each sample value occurs, L growing left from
  the center line and R right, on a log density axis (fraction of samples per
  row, 10⁻⁷ to 10⁻¹; 1025 rows from +1 to -1). Linear scale shows limiter
  ceilings (a shelf), clipping (spikes at full scale), asymmetry and DC
  offset. Log scale spaces rows evenly in dBFS (0 to -120 dB) on each side of
  a center row of exact zeros (digital silence), so at low levels the file's
  individual quantization steps separate into distinct lines. The live
  window is kept exact by adding samples as they enter and removing them as
  they leave; "whole file" is counted in the background pass. Values beyond
  full scale (float files) count in the outermost row.
- Bars (real-time analyzer): IEC 61260 / ISO 266 bands (31 third octaves,
  20 Hz to 20 kHz, or 10 octaves, 31.5 Hz to 16 kHz), each a 6th-order
  Butterworth band-pass normalized to unity gain at midband; a band whose
  upper edge is past Nyquist is a 6th-order high-pass at its lower edge, so it
  measures all of the band the file can hold. Every sample is filtered (f64).
  Band power is time-weighted per IEC 61672 (Fast τ = 125 ms, Slow τ = 1 s);
  level is the mid signal, and a full-scale sine reads 0 dB in its band
  (checked by `cargo test`, to within 0.05 dB from 31.5 Hz to 20 kHz). After
  a seek, four time constants of audio before the new position are replayed
  so the reading is right at once. The scale is 0 to -60 dB in 1.5 dB
  segments; the top lit segment is lit in proportion to how far the level
  reaches into it. Peak hold: 1.5 s, then falls at 20 dB/s. Constant-
  percentage bands read pink noise flat (an FFT reads white noise flat), so
  tilt doesn't apply. Stereo Pair colors each band by its R vs L power.
- Playback runs at the file's native sample rate when the device allows it.

## Env vars

- `DIRGE_STATS=1` prints fps and analysis cost every 2 s
- `DIRGE_KEYS="w r a"` presses those keys once the file has loaded (scripted
  testing); also accepts `tab`, `fwd` (seek +30 s), `hold` / `up` /
  `down` / `release` for the tape pane, and `scratch` (two seconds of a
  synthetic hand swinging the record back and forth)
- `DIRGE_SCRATCH_LOG=1` prints hand vs record position while a hand is on it
- `DIRGE_NO_SETTINGS=1` starts from defaults and never saves
- `DIRGE_ON_TOP=1` keeps the window above others (screenshot tests)
- `DIRGE_SIZE=WxH` sets the starting window size (default 1600x900)
- `DIRGE_SHORTLIST_DIR=path` keeps shortlists there instead of ~/Music/Shortlists
- `DIRGE_MUTE=1` plays silently (the clock still runs), useful for testing
- `DIRGE_SEPARATE=1` opens a deck of its own instead of handing files to the
  one running; `DIRGE_SOCKET=path` uses another socket for that
- `DIRGE_WAYLAND=1` runs as a native Wayland window instead of through
  XWayland (files can't be dropped on it then: winit 0.30 doesn't take them)

## License

MIT, see [LICENSE](LICENSE). The embedded font, DejaVu Sans Mono, is under its
own license: [assets/DejaVuSansMono-LICENSE](assets/DejaVuSansMono-LICENSE).

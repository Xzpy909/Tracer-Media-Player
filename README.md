# Tracer Player

A media player for Windows whose only decoders are the tracers. It is made to
find what they cannot do yet: whatever a tracer stops on is shown and put on a
list, and never handed to another decoder behind your back.

It opens MKV, WebM, MP4 and MOV files, and with `video-container-tracer` also TS,
M2TS, MPG, VOB, AVI, FLV, WMV, OGV, OGM, RM, MXF, NUT, WTV and more.

| | Tracer |
| --- | --- |
| Containers | `mkv-tracer`, `mp4-tracer`, `video-container-tracer` |
| Video | `av1-tracer`, `av2-tracer`, `r264-tracer`, `r265-tracer`, `vpx-tracer`, and `video-tracer` for all older and professional formats |
| Sound | `aac-tracer`, `opus-tracer`, `flac-tracer`, and `audio-tracer` for PCM, ADPCM, AC-3, E-AC-3, DTS, TrueHD, MP1, MP2, MP3, ALAC, Vorbis, WavPack and WMA |
| Subtitles | `subtitle-tracer`, and `ass-tracer`, which draws all text |
| Thumbnails | `jpeg-tracer` |

Atmos and DTS:X play as their normal channels.

`video-tracer` decodes MPEG-1, MPEG-2, MPEG-4 Part 2 (DivX, Xvid), Microsoft MPEG-4, WMV, VC-1,
H.263, Sorenson Spark, ProRes, Motion JPEG, DNxHD, DV, FFV1, HuffYUV, Ut Video, Theora, VP3,
VP6 and Cinepak. Interlaced video is shown as it is, with both fields at once.

AV2 plays from WebM and MKV, from MP4 as in the
[draft for it](https://github.com/AOMediaCodec/av2-isobmff), and from bare `.ivf` and `.obu` files,
which `av2-tracer` reads itself. OBU files do not say how fast they are, so they play with 30 pictures
per second. Bare files are read into memory as a whole. FFmpeg may not know AV2, and then it cannot
be compared.

Uncompressed video needs no tracer, only a container: Y4M, or AVI, MOV, MKV, NUT and MXF. The
player sorts the samples itself, for YUV and grey pictures with 8 to 16 bits and for RGB. The
names it knows are in `src/media/raw.rs`. Files with nothing but samples, such as `.yuv`, cannot
be opened, because they do not tell the size of the pictures.

## Subtitles

The CC button and C turn subtitles on and off. With several tracks, the button
opens a menu, which also names those that no tracer can read. There are three
kinds:

- Tracks of the file: SRT, ASS, SSA, WebVTT, PGS, VobSub, DVB, TextST, USF and
  ARIB in MKV, tx3g, WebVTT, TTML, CEA-608 and CEA-708 in MP4, and PGS, DVB,
  Teletext and others in TS and other files.
- Captions inside of H.264, HEVC and MPEG-2 video. They appear in the menu once some
  were found while playing.
- Files of their own. Those beside the video that start with its name, such as
  `Moonforge.en.srt` for `Moonforge.mkv`, are found by themselves. Others can be
  dropped on the window.

Fonts come from the file, or else from the computer.

## Use

```
TracerPlayer Moonforge.mkv --at 1:23 --paused
TracerPlayer --check Moonforge.mkv Calypso.mp4
TracerPlayer --check --until 0:20 --report gaps.txt Videos
TracerPlayer --compare Moonforge.mkv
```

`--check` decodes files without a window and prints what each tracer did, how
fast, and all gaps. With `--until 0:30` it stops after 30 seconds of the file.
It also takes folders, and adds all gaps sorted by how many files have them.
`--report` writes that list to a file, with the codec profiles and the commits of
the tracers but without any file names. The exit code is 1 if there are gaps. PowerShell does not wait for programs with
a window, so add `| Out-Host` there to see the result.

`--compare` decodes each picture with FFmpeg as well and lists those that differ.
`--at` and `--until` choose a part, and `--tolerance 2` allows samples to be off
by 2.

In the window, drop a folder or choose "Check a folder" for the same list. Ctrl+D
compares the open file with FFmpeg: the marks above the seek bar are the pictures
that differ, and while paused both versions are shown, with a border to drag.

FFmpeg is not part of the player. It runs as a program of its own, and only when
a comparison is asked for. The player takes `ffmpeg.exe` from its own folder, or
else from `PATH`. The variable `TRACER_FFMPEG` can name another one.

The controls go away 3 seconds after the mouse last moved, also while paused. The
window can be moved by dragging any empty part of it or the picture.

Pointing at the seek bar shows a small picture of that place. First it is the closest one that
is ready, and after a moment the very picture that the video shows at that time. Of AV1, only the
frames that this picture is built from are decoded, which are often less than a tenth of those
since the key frame. The rest of the bar gets key frames while the video plays, starting when the
mouse first moves over the window, and then pictures between them around the last place that the
mouse pointed at. This is done on one thread with low priority, and all of it waits when playing
needs the processor. The pictures are JPEG files in `Tracer Player thumbnails` in the temporary
folder until the video is closed.

| Key | |
| --- | --- |
| Space, K | Play or pause |
| ←, → and J, L | 5 and 10 seconds back or forward |
| `,` and `.` | One picture back or forward, while paused |
| 0 to 9 | Go to 0 to 90 % |
| ↑, ↓, M | Louder, quieter, mute |
| C | Subtitles |
| F, double click | Full screen, without pausing |
| Q | Quit |
| Ctrl+I | Inspector: which tracer does what, how long each step takes, what the file and the tracer say about the tracks, and the gaps |
| Ctrl+D | Compare with FFmpeg |
| N, P | Next or previous difference, while comparing |
| D | Show where the pictures differ, or both of them |
| Ctrl+O | Open a file, or drop one on the window |
| Ctrl+U | Look for updates |

## Updates

*Update tracers* on the start screen, the two arrows in the inspector and Ctrl+U look for
newer versions of the player and of each tracer, and list what an update would get. *Update*
builds them on this computer, puts the new program in the place of the old one, and starts it
where the video was. The video can go on while it builds.

This needs [Rust](https://rustup.rs) with the MSVC build tools. The first update builds
everything and takes several minutes, and later ones only what has changed. The builds are in
`%LOCALAPPDATA%\Tracer Player\update`, which can be deleted at any time.

The source of a tracer can be a branch (`main`), a commit (`5b92098`), or a folder on this
computer. If a tracer has changed so much that the player has to change too, the message of
the compiler is shown and nothing is replaced. To leave that tracer out, enter the commit in
use as its source.

## Build

```
cargo build --release
```

This gives `target/release/TracerPlayer.exe`. `cargo build --profile fast` takes
less time while working on the player.

Each tracer is pinned to a commit in `Cargo.toml`. To try a version from a
folder, add this to the end of that file:

```toml
[patch."https://github.com/Xzpy909/r264-tracer"]
r264-tracer = { path = "../r264-tracer" }
```

## Inside

`src/media` opens files and has one thin adapter for each tracer, `src/player`
plays in time with one thread each for reading, pictures and sound, two for
subtitles and one for thumbnails, and `src/ui`
draws with `wgpu` and `egui`. `src/update.rs` makes updates. `src/check.rs`, `src/folder.rs` and
`src/compare.rs` look for gaps, without needing the window. The sound card sets the clock. Pictures go to the
graphics card with all their bits, and a shader turns them into RGB.

The fonts are [Roboto](https://github.com/googlefonts/roboto-classic) and
[Roboto Mono](https://github.com/googlefonts/robotomono), under the SIL Open Font
License in `src/ui/fonts/OFL.txt`. They are built into the program.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

If you pass on Tracer Player or a program that contains parts of it, please give credit: keep the
copyright line and the text of the license that you chose. With the Apache License,
[NOTICE](NOTICE) belongs to it too. It also names the work of others that is in the program, which
keeps its own licenses.

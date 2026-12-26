# Tracer Media Player

A media player for Windows whose only decoders are the tracers. It is made to
find what they cannot do yet: whatever a tracer stops on is shown and put on a
list, and never handed to another decoder behind your back.

It opens MKV, WebM, MP4 and MOV files.

| | Tracer |
| --- | --- |
| Containers | `mkv-tracer`, `mp4-tracer` |
| Video | `av1-tracer`, `r264-tracer`, `r265-tracer`, `vpx-tracer` |
| Sound | `aac-tracer`, `opus-tracer`, and PCM without any |

`flac-tracer` and `mp3-tracer` only read whole files, so FLAC and MP3 inside a
video are on the list of gaps. Subtitles are not shown yet.

## Use

```
TracerPlayer Moonforge.mkv --at 1:23 --paused
TracerPlayer --check Moonforge.mkv Calypso.mp4
```

`--check` decodes files without a window and prints what each tracer did, how
fast, and all gaps. With `--until 0:30` it stops after 30 seconds of the file.
The exit code is 1 if there are gaps. PowerShell does not wait for programs with
a window, so add `| Out-Host` there to see the result.

| Key | |
| --- | --- |
| Space, K | Play or pause |
| ←, → and J, L | 5 and 10 seconds back or forward |
| `,` and `.` | One picture back or forward, while paused |
| 0 to 9 | Go to 0 to 90 % |
| ↑, ↓, M | Louder, quieter, mute |
| F, double click | Full screen |
| Ctrl+I | Which tracer does what, and the gaps |
| Ctrl+O | Open a file, or drop one on the window |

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
plays in time with one thread each for reading, pictures and sound, and `src/ui`
draws with `wgpu` and `egui`. The sound card sets the clock. Pictures go to the
graphics card with all their bits, and a shader turns them into RGB.

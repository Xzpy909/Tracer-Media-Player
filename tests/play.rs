//! Plays the clips, without a window.

use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use tracer_player::check::check;
use tracer_player::gaps::GapKind;
use tracer_player::media::{StreamKind, shrink};
use tracer_player::player::{Player, Step};

const MILLI: i64 = 1_000_000;

fn clip(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "clips", name]
        .iter()
        .collect()
}

fn open(name: &str, start: i64) -> Player {
    Player::open(&clip(name), start, || {}).unwrap()
}

/// Calls `tick` until a picture comes, and returns its time in milliseconds.
fn next_picture(player: &mut Player) -> i64 {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(shown) = player.tick() {
            return shown.time / MILLI;
        }
        sleep(Duration::from_millis(1));
    }
    panic!("no picture came");
}

/// Clips with 50 pictures and 2 seconds of sound, and their tracers for the
/// container and the sound.
const CLIPS: [(&str, &str, Option<&str>); 36] = [
    ("h264_aac.mp4", "mp4-tracer", Some("aac-tracer")),
    ("hevc_opus.mkv", "mkv-tracer", Some("opus-tracer")),
    ("vp9_opus.webm", "mkv-tracer", Some("opus-tracer")),
    ("vp8.webm", "mkv-tracer", None),
    ("av1.mp4", "mp4-tracer", None),
    ("av2.webm", "mkv-tracer", None),
    ("av2.mp4", "mp4-tracer", None),
    ("av2.ivf", "av2-tracer", None),
    ("lossless_flac.mkv", "mkv-tracer", Some("flac-tracer")),
    ("h264_dts.mkv", "mkv-tracer", Some("audio-tracer")),
    ("h264_truehd.mkv", "mkv-tracer", Some("audio-tracer")),
    ("h264_wavpack.mkv", "mkv-tracer", Some("audio-tracer")),
    ("h264_alac.mov", "mp4-tracer", Some("audio-tracer")),
    ("h264_mp3.mp4", "mp4-tracer", Some("audio-tracer")),
    (
        "h264_ac3.ts",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "hevc_eac3.m2ts",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "h264_adpcm.avi",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "h264_wma.wmv",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "vp8_vorbis.ogv",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    ("mpeg2.mkv", "mkv-tracer", None),
    ("mpeg4.mp4", "mp4-tracer", None),
    ("mpeg4_avi.mkv", "mkv-tracer", None),
    ("cinepak.mov", "mp4-tracer", None),
    ("huffyuv_rgb.mkv", "mkv-tracer", None),
    ("prores.mkv", "mkv-tracer", None),
    ("theora.mkv", "mkv-tracer", None),
    ("wmv2.mkv", "mkv-tracer", None),
    ("raw10.y4m", "video-container-tracer", None),
    ("raw_rgb.avi", "video-container-tracer", None),
    ("raw_uyvy.mkv", "mkv-tracer", None),
    ("raw_v210.mov", "mp4-tracer", None),
    (
        "mpeg2_mp2.mpg",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "mpeg4_adpcm.avi",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    (
        "wmv2_wma.wmv",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
    ("spark.flv", "video-container-tracer", None),
    (
        "theora_vorbis.ogv",
        "video-container-tracer",
        Some("audio-tracer"),
    ),
];

#[test]
fn decodes_every_codec() {
    for (name, container, sound) in CLIPS {
        let report = check(&clip(name), None).unwrap();
        assert!(report.is_clean(), "{name}: {}", report.text());
        assert_eq!(report.container, container, "{name}");
        let mut tracer = None;
        for stream in &report.streams {
            match stream.stream.kind {
                StreamKind::Video => assert_eq!(stream.output, 50, "{name}"),
                _ => {
                    tracer = stream.stream.codec.tracer();
                    let length = stream.output as f64 / f64::from(stream.sample_rate);
                    assert!(
                        (1.9..2.2).contains(&length),
                        "{name} has {length} s of sound"
                    );
                }
            }
        }
        assert_eq!(tracer, sound, "{name}");
    }
}

#[test]
fn lists_gaps() {
    let report = check(&clip("animation_pcm.mov"), None).unwrap();
    assert_eq!(report.gaps.list().len(), 1);
    let gap = &report.gaps.list()[0];
    assert_eq!((gap.kind, gap.codec.as_str()), (GapKind::NoTracer, "rle "));
}

#[test]
fn plays_in_time() {
    for name in [
        "h264_aac.mp4",
        "av1.mp4",
        "h264_adpcm.avi",
        "h264_wma.wmv",
        "h264_truehd.mkv",
    ] {
        let mut player = open(name, 0);
        assert_eq!(next_picture(&mut player), 0);
        player.play();
        let start = Instant::now();
        let mut pictures = 1;
        while player.is_playing() {
            if let Some(shown) = player.tick() {
                pictures += 1;
                let late = player.position() - shown.time;
                assert!((0..60 * MILLI).contains(&late), "{name}: {late} ns late");
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{name} does not end"
            );
            sleep(Duration::from_millis(2));
        }
        let time = start.elapsed().as_secs_f64();
        assert!((1.8..2.6).contains(&time), "{name} took {time} s");
        assert_eq!(pictures + player.dropped(), 50, "{name}");
        // Once more from the start.
        player.play();
        assert_eq!(next_picture(&mut player), 0);
    }
}

#[test]
fn measures_what_it_does() {
    let mut player = open("h264_aac.mp4", 0);
    next_picture(&mut player);
    player.play();
    while player.is_playing() {
        player.tick();
        sleep(Duration::from_millis(2));
    }
    let measures = player.measures();
    assert_eq!(measures.pictures.len(), 50);
    assert_eq!(measures.limit(), 40 * MILLI);
    assert!(measures.pictures[0].is_key);
    assert!(measures.pictures.iter().all(|picture| picture.bytes > 0));
    for step in [Step::Read, Step::Video, Step::Sound] {
        assert!(measures.step(step).average().is_some(), "{step:?}");
    }
    assert!(measures.bit_rate().unwrap() > 0.0);
}

#[test]
fn jumps_to_the_right_picture() {
    for (name, ..) in CLIPS {
        // In some of them the sound starts a little before the pictures.
        let first = next_picture(&mut open(name, 0));
        assert!(first < 50, "{name} starts at {first} ms");
        // That time is rounded down.
        let shift = first + i64::from(first > 0);
        let mut player = open(name, (1500 + shift) * MILLI);
        assert_eq!(next_picture(&mut player), 1480 + first, "{name}");
        // The length in this file leaves out the last packet, which has two pictures.
        let last = if name == "av2.webm" { 1920 } else { 1960 };
        for (target, expected) in [(100, 80), (1990, last), (1000, 1000), (990, 960)] {
            player.seek((target + shift) * MILLI);
            assert_eq!(
                next_picture(&mut player),
                expected + first,
                "{name} at {target} ms"
            );
        }
        assert!(
            player.gaps().list().is_empty(),
            "{name}: {}",
            player.gaps().report()
        );
    }
}

#[test]
fn steps_through_pictures() {
    let mut player = open("h264_aac.mp4", 1000 * MILLI);
    assert_eq!(next_picture(&mut player), 1000);
    for expected in [1040, 1080] {
        while player.next_time().is_none() {
            sleep(Duration::from_millis(1));
        }
        player.step_forward();
        assert_eq!(next_picture(&mut player), expected);
    }
    for expected in [1040, 1000, 960] {
        player.step_back();
        assert_eq!(next_picture(&mut player), expected);
    }
}

#[test]
fn plays_the_rest_around_a_gap() {
    let mut player = open("animation_pcm.mov", 0);
    player.play();
    let start = Instant::now();
    while player.is_playing() && start.elapsed() < Duration::from_secs(5) {
        assert!(player.tick().is_none());
        sleep(Duration::from_millis(5));
    }
    let time = start.elapsed().as_secs_f64();
    assert!((0.3..1.0).contains(&time), "it took {time} s");
    assert_eq!(player.missing_video().unwrap().kind, GapKind::NoTracer);
}

#[test]
fn makes_thumbnails() {
    const BOX: (usize, usize) = (160, 120);
    for (name, ..) in CLIPS {
        let mut player = open(name, 0);
        assert_eq!(player.best_thumbnail(0), None, "{name}");
        player.start_thumbnails(BOX);
        player.want_thumbnail(Some(1500 * MILLI));
        // The first one can be a key frame, but not for long. Pictures last up to
        // 0.1 seconds in these files.
        let start = Instant::now();
        let key = loop {
            match player.best_thumbnail(1500 * MILLI) {
                Some(key) if (1400 * MILLI..=1500 * MILLI).contains(&key) => break key,
                key => assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "{name} only has {key:?}"
                ),
            }
            player.tick();
            sleep(Duration::from_millis(1));
        };
        let small = player.load_thumbnail(key).unwrap();

        // It has to be what the player shows at that time, or a little later if
        // the file only tells when to decode it.
        player.seek(key + MILLI);
        let mut streams = player.streams().iter();
        let format = streams.find_map(|stream| stream.video.as_ref()).unwrap();
        let format = format.clone();
        let count = if format.coding.has_decoding_times {
            4
        } else {
            1
        };
        let mut difference = f32::INFINITY;
        for _ in 0..count {
            next_picture(&mut player);
            let shown = &player.current().unwrap().picture;
            let expected = shrink(shown, &format, BOX);
            let sizes = [&small, &expected].map(|picture| (picture.width, picture.height));
            assert_eq!(sizes[0], sizes[1], "{name}");
            let pairs = small.rgb.iter().zip(&expected.rgb);
            let sum: u32 = pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
            difference = difference.min(sum as f32 / small.rgb.len() as f32);
            while player.next_time().is_none() {
                sleep(Duration::from_millis(1));
            }
            player.step_forward();
        }
        assert!(difference < 4.0, "{name} is off by {difference}");
    }
}

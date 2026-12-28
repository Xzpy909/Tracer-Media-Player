//! Plays the clips, without a window.

use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use tracer_player::check::check;
use tracer_player::gaps::GapKind;
use tracer_player::media::StreamKind;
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

#[test]
fn decodes_every_codec() {
    for name in [
        "h264_aac.mp4",
        "hevc_opus.mkv",
        "vp9_opus.webm",
        "vp8.webm",
        "av1.mp4",
        "mpeg2.mkv",
        "mpeg4.mp4",
        "mpeg4_avi.mkv",
        "cinepak.mov",
        "huffyuv_rgb.mkv",
        "prores.mkv",
        "theora.mkv",
        "wmv2.mkv",
    ] {
        let report = check(&clip(name), None).unwrap();
        assert!(report.is_clean(), "{name}: {}", report.text());
        for stream in &report.streams {
            match stream.stream.kind {
                StreamKind::Video => assert_eq!(stream.output, 50, "{name}"),
                _ => {
                    let length = stream.output as f64 / f64::from(stream.sample_rate);
                    assert!(
                        (1.9..2.2).contains(&length),
                        "{name} has {length} s of sound"
                    );
                }
            }
        }
    }
}

#[test]
fn lists_gaps() {
    let report = check(&clip("lossless_flac.mkv"), None).unwrap();
    let gaps: Vec<_> = report
        .gaps
        .list()
        .iter()
        .map(|gap| (gap.kind, gap.tracer))
        .collect();
    assert!(
        gaps.contains(&(GapKind::Unsupported, Some("r264-tracer"))),
        "{gaps:?}"
    );
    assert!(
        gaps.contains(&(GapKind::NoTracer, Some("flac-tracer"))),
        "{gaps:?}"
    );
    let report = check(&clip("animation_pcm.mov"), None).unwrap();
    assert_eq!(report.gaps.list().len(), 1);
    assert_eq!(report.gaps.list()[0].codec, "rle ");
}

#[test]
fn plays_in_time() {
    for name in ["h264_aac.mp4", "av1.mp4"] {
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
    for name in [
        "h264_aac.mp4",
        "hevc_opus.mkv",
        "vp9_opus.webm",
        "vp8.webm",
        "av1.mp4",
        "mpeg2.mkv",
        "mpeg4.mp4",
        "mpeg4_avi.mkv",
        "cinepak.mov",
        "huffyuv_rgb.mkv",
        "prores.mkv",
        "theora.mkv",
        "wmv2.mkv",
    ] {
        let mut player = open(name, 1500 * MILLI);
        assert_eq!(next_picture(&mut player), 1480, "{name}");
        for (target, expected) in [(100, 80), (1999, 1960), (1000, 1000), (990, 960)] {
            player.seek(target * MILLI);
            assert_eq!(next_picture(&mut player), expected, "{name} at {target} ms");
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

    let player = open("lossless_flac.mkv", 0);
    while player.missing_video().is_none() {
        assert!(start.elapsed() < Duration::from_secs(10));
        sleep(Duration::from_millis(5));
    }
    assert_eq!(player.missing_video().unwrap().tracer, Some("r264-tracer"));
}

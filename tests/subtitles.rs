//! Shows subtitles, without a window.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use tracer_player::check::check;
use tracer_player::media::StreamKind;
use tracer_player::player::{Overlay, OverlayPart, Player, SubtitleTrack, SubtitleView};

const SECOND: i64 = 1_000_000_000;

fn clip(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "subtitles", name]
        .iter()
        .collect()
}

fn open(name: &str, seconds: i64) -> Player {
    Player::open(&clip(name), seconds * SECOND, || {}).unwrap()
}

fn wait_for<T>(what: &str, mut find: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if let Some(found) = find() {
            return found;
        }
        sleep(Duration::from_millis(5));
    }
    panic!("{what} did not come");
}

/// Chooses the track with some words in its label.
fn choose(player: &mut Player, words: &str) -> SubtitleTrack {
    let track = wait_for(words, || {
        player.tick();
        let mut tracks = player.subtitle_tracks().into_iter();
        tracks.find(|track| track.label.contains(words))
    });
    assert_eq!(track.obstacle, None);
    player.select_subtitles(Some(track.id));
    track
}

fn overlay(player: &mut Player) -> Arc<Overlay> {
    player.tick();
    let view = SubtitleView {
        time: 0,
        size: (640, 360),
        border: (0.0, 0.0),
        covered: 0.0,
    };
    player.look_at_subtitles(view).0
}

/// Waits until there is a number of parts, and until that stays so.
fn parts(player: &mut Player, count: usize) -> Vec<OverlayPart> {
    let mut since = Instant::now();
    let time = player.position() / SECOND;
    wait_for(&format!("{count} parts at {time} s"), || {
        let overlay = overlay(player);
        if overlay.parts.len() != count || player.is_waiting() {
            since = Instant::now();
        }
        let is_steady = since.elapsed() > Duration::from_millis(300);
        is_steady.then(|| overlay.parts.clone())
    })
}

#[test]
fn shows_text_that_started_long_before() {
    let mut player = open("tracks.mkv", 75);
    choose(&mut player, "SRT");
    let one = parts(&mut player, 1).remove(0);
    assert!(one.place[1] > 0.8, "{:?}", one.place);
    // A second line above it.
    player.seek(71 * SECOND);
    let start = Instant::now();
    wait_for("the second line", || {
        let parts = &overlay(&mut player).parts;
        (parts.len() == 1 && parts[0].place[3] > one.place[3] * 1.5).then_some(())
    });
    assert!(start.elapsed() < Duration::from_secs(10));
    player.seek(85 * SECOND);
    parts(&mut player, 0);
    player.seek(0);
    parts(&mut player, 0);
    player.seek(2 * SECOND);
    parts(&mut player, 1);
    player.select_subtitles(None);
    parts(&mut player, 0);
    assert!(player.gaps().list().is_empty());
}

#[test]
fn keeps_the_style_of_ass() {
    let mut player = open("tracks.mkv", 30);
    choose(&mut player, "ASS");
    let part = parts(&mut player, 1).remove(0);
    // It is red, and at the top.
    assert!(part.place[1] < 0.2, "{:?}", part.place);
    let (pixels, _) = part.pixels.as_chunks::<4>();
    assert!(pixels.contains(&[255, 0, 0, 255]));
    assert!(pixels.iter().all(|[_, g, b, _]| (*g, *b) == (0, 0)));
}

#[test]
fn shows_pictures_after_a_jump() {
    let mut player = open("tracks.mkv", 60);
    choose(&mut player, "PGS");
    let late = parts(&mut player, 1).remove(0);
    assert_eq!(late.size, [1100, 80]);
    player.seek(2 * SECOND);
    let early = wait_for("another picture", || {
        let overlay = overlay(&mut player);
        let part = overlay.parts.first()?;
        (part.pixels != late.pixels).then(|| part.clone())
    });
    assert_eq!(early.place, late.place);
    for (seconds, count) in [(3, 0), (5, 1), (80, 0), (68, 1), (75, 0)] {
        player.seek(seconds * SECOND);
        parts(&mut player, count);
    }
}

#[test]
fn finds_text_in_mp4_and_beside_it() {
    let mut player = open("text.mp4", 5);
    choose(&mut player, "tx3g");
    parts(&mut player, 1);
    player.seek(15 * SECOND);
    parts(&mut player, 0);
    choose(&mut player, "text.en.srt");
    parts(&mut player, 1);
}

#[test]
fn finds_captions_in_the_video() {
    let mut player = open("captions.mkv", 0);
    player.play();
    let track = choose(&mut player, "CC1");
    player.pause();
    assert!(track.label.contains("in the video"), "{}", track.label);
    for (seconds, count) in [(3, 1), (12, 0), (8, 1), (0, 0)] {
        player.seek(seconds * SECOND);
        parts(&mut player, count);
    }
}

#[test]
fn checks_subtitles_too() {
    let report = check(&clip("tracks.mkv"), None).unwrap();
    assert!(report.is_clean(), "{}", report.text());
    let subtitles = report.streams.iter();
    let subtitles = subtitles.filter(|report| report.stream.kind == StreamKind::Subtitle);
    let output: Vec<u64> = subtitles.map(|report| report.output).collect();
    assert_eq!(output, [2, 1, 4]);
}

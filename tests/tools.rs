//! The tools that look for gaps, on the clips in `tests/clips`.

use std::path::{Path, PathBuf};

use tracer_player::compare::{Settings, Summary, compare, find_ffmpeg, reference};
use tracer_player::folder::{FolderReport, find_videos};

const MILLISECOND: i64 = 1_000_000;

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/clips")
        .join(name)
}

/// These tests cannot do anything without FFmpeg.
fn ffmpeg() -> Option<PathBuf> {
    let ffmpeg = find_ffmpeg();
    if ffmpeg.is_none() {
        eprintln!("skipped, because FFmpeg was not found");
    }
    ffmpeg
}

#[test]
fn agrees_with_ffmpeg() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let mut settings = Settings {
        ffmpeg,
        start: 0,
        until: None,
        tolerance: 0,
    };
    let count = |name: &str, settings: &Settings| {
        let mut summary = Summary::default();
        compare(&clip(name), settings, |verdict| {
            summary.add(verdict);
            true
        })
        .unwrap();
        assert!(summary.others.is_empty(), "{name}: {:?}", summary.others);
        summary.same
    };
    for name in [
        "av1.mp4",
        "h264_aac.mp4",
        "hevc_opus.mkv",
        "vp8.webm",
        "vp9_opus.webm",
        "mpeg2.mkv",
        "mpeg4.mp4",
        "mpeg4_avi.mkv",
        "cinepak.mov",
        "huffyuv_rgb.mkv",
        "prores.mkv",
        "theora.mkv",
        "wmv2.mkv",
    ] {
        assert_eq!(count(name, &settings), 50, "{name}");
    }
    settings.start = 1000 * MILLISECOND;
    settings.until = Some(1200 * MILLISECOND);
    assert_eq!(count("hevc_opus.mkv", &settings), 5);
    assert_eq!(count("mpeg4_avi.mkv", &settings), 5);
    let gap = compare(&clip("lossless_flac.mkv"), &settings, |_| true);
    assert!(gap.unwrap_err().contains("lossless"));
}

#[test]
fn gets_one_picture_from_ffmpeg() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let time = 1480 * MILLISECOND;
    let (found, picture) = reference(&ffmpeg, &clip("h264_aac.mp4"), time, None).unwrap();
    assert_eq!(found, time);
    assert_eq!(picture.planes.len(), 3);
    // The times in this one are those of an AVI file.
    let (found, _) = reference(&ffmpeg, &clip("mpeg4_avi.mkv"), time, None).unwrap();
    assert_eq!(found, time);
    let end = 5000 * MILLISECOND;
    assert!(reference(&ffmpeg, &clip("h264_aac.mp4"), end, None).is_err());
}

#[test]
fn sorts_the_gaps_of_a_folder() {
    let videos = find_videos(&clip("")).unwrap();
    assert_eq!(videos.len(), 16);
    let mut report = FolderReport::default();
    for video in &videos {
        report.check_file(video, None);
    }
    // The same gap in another file.
    let copy = Path::new("Moonforge.mkv");
    let lossless = tracer_player::check::check(&clip("lossless_flac.mkv"), None).unwrap();
    report.add_report(copy, &lossless);
    assert_eq!((report.checked, report.clean), (17, 14));
    let files: Vec<usize> = report.gaps.iter().map(|gap| gap.files.len()).collect();
    assert_eq!(files, [2, 2, 1]);
    let text = report.text();
    assert!(text.contains("2 files: r264-tracer"), "{text}");
    assert!(text.contains("High 4:4:4 Predictive"), "{text}");
    assert!(
        !text.contains("Moonforge") && !text.contains(".mkv"),
        "{text}"
    );
}

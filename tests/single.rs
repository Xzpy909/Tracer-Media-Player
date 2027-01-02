//! Single pictures have to be the same as when everything is decoded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tracer_player::media::{
    Picture, Plane, SinglePictures, Source, Stream, StreamKind, VideoDecoder,
};

const MILLI: i64 = 1_000_000;

fn open(name: &str) -> (Source, Stream) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/clips");
    let path: PathBuf = folder.join(name);
    let mut source = Source::open(&path).unwrap();
    let mut streams = source.streams().iter();
    let stream = streams.find(|stream| stream.kind == StreamKind::Video);
    let stream = stream.unwrap().clone();
    source.select(&[stream.index]);
    (source, stream)
}

/// All pictures by their times.
fn decode_all(source: &mut Source, stream: &Stream) -> BTreeMap<i64, Vec<Plane>> {
    let mut all = BTreeMap::new();
    let mut decoder = VideoDecoder::new(stream).unwrap();
    let mut take = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture().unwrap() {
            all.insert(picture.tag.unwrap(), picture.planes);
        }
    };
    while let Some(packet) = source.next_packet().unwrap() {
        let time = packet.time.unwrap();
        decoder.decode(&packet.data, time, packet.time).unwrap();
        take(&mut decoder);
    }
    decoder.flush();
    take(&mut decoder);
    all
}

#[test]
fn single_pictures_are_right() {
    for name in [
        "av1.mp4",
        "av2.mp4",
        "h264_aac.mp4",
        "hevc_opus.mkv",
        "mpeg2.mkv",
        "prores.mkv",
        "theora.mkv",
        "vp8.webm",
        "vp9_opus.webm",
    ] {
        let (mut source, stream) = open(name);
        let all = decode_all(&mut source, &stream);
        let forward: Vec<i64> = (0..12).map(|step| step * 170 * MILLI).collect();
        let back: Vec<i64> = forward.iter().rev().copied().collect();
        let mixed = [7, 2, 3, 11, 10, 0, 5].map(|step| step * 170 * MILLI + 1);
        for times in [forward, back, mixed.to_vec()] {
            let decoder = VideoDecoder::new(&stream).unwrap();
            let mut pictures = SinglePictures::new(&stream, decoder);
            for time in times {
                let mut has_it = false;
                let mut give = |shown: std::ops::Range<i64>, picture: &Picture| {
                    let is_same = all[&shown.start] == picture.planes;
                    assert!(is_same, "{name} is wrong at {shown:?} ns");
                    has_it |= shown.contains(&time);
                };
                let is_found = pictures.decode(&mut source, time, 0, &mut |_| true, &mut give);
                assert!(is_found && has_it, "{name} has no picture at {time} ns");
            }
        }
    }
}

#[test]
fn skips_what_is_not_needed() {
    let (mut source, stream) = open("av1.mp4");
    let decoder = VideoDecoder::new(&stream).unwrap();
    let mut pictures = SinglePictures::new(&stream, decoder);
    let time = 900 * MILLI;
    let mut count = 0;
    let mut goes_on = |_: &_| {
        count += 1;
        true
    };
    assert!(pictures.decode(&mut source, time, 0, &mut goes_on, &mut |_, _| {}));
    println!("{count} packets");
    assert!(count < 12, "it took {count} packets");

    // Nothing comes out if it has to stop.
    let mut give = |_, _: &Picture| panic!("it goes on");
    assert!(!pictures.decode(&mut source, 0, 0, &mut |_| false, &mut give));
}

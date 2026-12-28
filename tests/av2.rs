//! AV2 in all files that can have it. The clips hold the same video, with
//! pictures that are stored in another order than they are shown.

use std::path::Path;

use tracer_player::media::{Codec, Picture, Source, VideoDecoder, profile, sample_format};

/// All pictures from `start` on, with the time of their packet.
fn pictures(name: &str, start: i64) -> Vec<(Option<i64>, Picture)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut source = Source::open(&path.join("tests/clips").join(name)).unwrap();
    let stream = source.streams()[0].clone();
    assert_eq!(stream.codec, Codec::Av2);
    assert_eq!(
        profile(&stream).unwrap(),
        "Main 4:2:0 10 IP0, level 2.0",
        "{name}"
    );
    let format = sample_format(&stream).unwrap();
    assert_eq!(
        (format.depth, format.chroma_shift),
        ((10, 10), Some((1, 1)))
    );
    let mut decoder = VideoDecoder::new(&stream).unwrap();
    source.select(&[0]);
    source.seek(start).unwrap();
    let (mut times, mut pictures) = (Vec::new(), Vec::new());
    let mut is_open = true;
    while is_open {
        match source.next_packet().unwrap() {
            Some(packet) => {
                times.push(packet.time);
                let tag = times.len() as i64 - 1;
                decoder.decode(&packet.data, tag, packet.time).unwrap();
            }
            None => {
                decoder.flush();
                is_open = false;
            }
        }
        while let Some(mut picture) = decoder.next_picture().unwrap() {
            let time = picture.tag.take().and_then(|tag| times[tag as usize]);
            pictures.push((time, picture));
        }
    }
    pictures
}

#[test]
fn gives_the_same_pictures_from_all_files() {
    const PICTURE: i64 = 40_000_000;
    let all = pictures("av2.mp4", 0);
    assert_eq!(all.len(), 50);
    for (index, (time, _)) in all.iter().enumerate() {
        assert_eq!(*time, Some(index as i64 * PICTURE));
    }
    for name in ["av2.webm", "av2.ivf", "av2.obu"] {
        let found = pictures(name, 0);
        assert_eq!(found.len(), 50, "{name}");
        for (index, (one, other)) in found.iter().zip(&all).enumerate() {
            assert!(one.1 == other.1, "{name}: picture {index} is different");
            // Several pictures can be in the same packet.
            if name != "av2.obu" {
                assert!(one.0.is_none() || one.0 == other.0, "{name}: {index}");
            }
        }
        // The second half starts with a key frame.
        let half = pictures(name, 1_200_000_000);
        assert_eq!(half.len(), 25, "{name}");
        assert!(half.iter().zip(&all[25..]).all(|(a, b)| a.1 == b.1));
    }
}
